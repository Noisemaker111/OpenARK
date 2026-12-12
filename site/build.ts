// Stage only the approved Windows executable and public site assets.
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync, readdirSync, copyFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { strict as assert } from "node:assert";

const site = import.meta.dir;
const exe = resolve(process.argv[2] ?? "installer/target/release/ark-patcher.exe");
const bytes = readFileSync(exe);
const sha = createHash("sha256").update(bytes).digest("hex");
assert.equal(sha, "023911dac942e4267155943c13c488da9eb09935dc2653f2851b6deecaf14b11", "Expected approved early build v14");
const out = join(site, "target/public");
mkdirSync(out, { recursive: true });
const assets = ["index.html", "_headers", "guide.js", "island.css", "implant.svg", "installer.png"];
const allowed = [...assets, "OpenARK.exe", "OpenARK.exe.sha256"];
assert(readdirSync(out).every(name => allowed.includes(name)), "Unexpected public files");
writeFileSync(join(out, "OpenARK.exe"), bytes);
writeFileSync(join(out, "OpenARK.exe.sha256"), sha + "  OpenARK.exe\n");
for (const file of assets) copyFileSync(join(site, file), join(out, file));
console.log("Staged OpenARK.exe", bytes.length, sha);
