// Stage only the approved Windows executable and public site assets.
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync, readdirSync, copyFileSync, unlinkSync } from "node:fs";
import { join, resolve } from "node:path";
import { strict as assert } from "node:assert";

import { ASSUMPTIONS, buildReport } from "../tools/stream-simulation";
import { renderSimulationHtml } from "../tools/stream-simulation-html";
import sample from "./ase-sample.json";

const site = import.meta.dir;
const args = process.argv.slice(2);
let exeArg: string | undefined;
let tag = process.env.OPENARK_RELEASE_TAG || "";
let expectedSha = process.env.OPENARK_EXE_SHA256?.trim().toLowerCase();
for (let i = 0; i < args.length; i++) {
  if (args[i] === "--tag" && args[i + 1]) {
    tag = args[++i];
  } else if (args[i] === "--sha256" && args[i + 1]) {
    expectedSha = args[++i].trim().toLowerCase();
  } else if (!args[i].startsWith("--") && !exeArg) {
    exeArg = args[i];
  }
}
assert(exeArg, "usage: bun site/build.ts <OpenARK.exe> [--tag vX.Y.Z] [--sha256 <hex>]");
const exe = resolve(exeArg);
const bytes = readFileSync(exe);
assert(bytes.length > 0 && bytes[0] === 0x4d && bytes[1] === 0x5a, "Expected valid Windows PE executable");

// version.json must carry the version the exe reports, or the in-app updater
// reinstalls it on every start. Never guess from the newest Git tag: a dev
// build would be published under a release label.
const STRICT_TAG = /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
if (process.platform === "win32") {
  const reported = execFileSync(exe, ["--version"], { encoding: "utf8", timeout: 30_000 }).trim().replace(/^OpenARK\s+/, "");
  assert.match(reported, STRICT_TAG, `${exe} reports ${reported}; its version is APP_VERSION in openark-blood-ui/backend.blood`);
  if (tag) assert.equal(reported, tag, `--tag ${tag} does not match the exe version ${reported}`);
  tag = reported;
} else {
  assert(tag && expectedSha, "Off Windows the exe cannot report its version: pass --tag vX.Y.Z and --sha256 from the release");
}
assert.match(tag, STRICT_TAG, `Expected semver tag vX.Y.Z, got ${tag}`);
// When the caller (app-release) passes the SHA-256 it already verified against the
// published GitHub asset, trust it instead of re-hashing the whole exe a second time
// (Stage 134). Standalone runs without --sha256 hash here exactly as before.
const sha = expectedSha ?? createHash("sha256").update(bytes).digest("hex");

const versionedName = `OpenARK-${tag}.exe`;
const versionedShaName = `${versionedName}.sha256`;
const out = join(site, "target/public");
mkdirSync(out, { recursive: true });
const assets = ["index.html", "_headers", "guide.js", "island.css", "implant.svg", "installer.png"];
const staticAllowed = [...assets, "simulation.html", "simulation.js", "simulation.css", "OpenARK.exe", "OpenARK.exe.sha256", "version.json"];
for (const name of readdirSync(out)) {
  if (/^OpenARK-v\d+\.\d+\.\d+\.exe(\.sha256)?$/.test(name)) {
    unlinkSync(join(out, name));
    continue;
  }
  assert(staticAllowed.includes(name), `Unexpected public file: ${name}`);
}

writeFileSync(join(out, versionedName), bytes);
writeFileSync(join(out, versionedShaName), `${sha}  ${versionedName}\n`);
writeFileSync(join(out, "OpenARK.exe"), bytes);
writeFileSync(join(out, "OpenARK.exe.sha256"), `${sha}  OpenARK.exe\n`);
writeFileSync(
  join(out, "version.json"),
  JSON.stringify({ tag, asset: versionedName, sha256: sha, size: bytes.length }, null, 2) + "\n",
);

for (const file of assets) {
  if (file === "index.html") {
    const html = readFileSync(join(site, file), "utf8")
      .replaceAll('href="OpenARK.exe"', `href="${versionedName}"`)
      .replaceAll('download="OpenARK.exe"', `download="${versionedName}"`)
      .replaceAll('download>OpenARK.exe</a>', `download="${versionedName}">${versionedName}</a>`)
      .replaceAll('href="OpenARK.exe.sha256"', `href="${versionedShaName}"`)
      .replaceAll('.\\OpenARK.exe', `.\\${versionedName}`)
      .replaceAll("v0.1.0", tag);
    writeFileSync(join(out, file), html);
  } else if (file === "_headers") {
    const baseHeaders = readFileSync(join(site, file), "utf8")
      .replace(/\/OpenARK\.exe[\s\S]*$/, "")
      .trimEnd();
    const downloadHeaders = `${baseHeaders}
/${versionedName}
  Content-Type: application/octet-stream
  Content-Disposition: attachment; filename="${versionedName}"
/OpenARK.exe
  Content-Type: application/octet-stream
  Content-Disposition: attachment; filename="${versionedName}"
/version.json
  Content-Type: application/json; charset=utf-8
`;
    writeFileSync(join(out, file), downloadHeaders);
  } else {
    copyFileSync(join(site, file), join(out, file));
  }
}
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
console.log("Staged OpenARK.exe", bytes.length, sha);
