#!/usr/bin/env bun
/**
 * Puts the client DLL players download (the panel's Join pack and d3d11.dll link) on the
 * VPS: builds it, uploads it next to the old one and swaps it in with one rename, so a
 * download never gets half a file. Run it only after a `run.ts` join passed with that build.
 *
 *   bun tools/publish-client-dll.ts            build, then publish
 *   bun tools/publish-client-dll.ts --no-build publish target/release/d3d11.dll as is
 */
import { spawnSync } from "node:child_process";
import { existsSync, statSync } from "node:fs";
import { join, resolve } from "node:path";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";

const repo = resolve(import.meta.dir, "..");
const dll = join(repo, "target", "release", "d3d11.dll");
const run = (cmd: string, args: string[]) => {
  const r = spawnSync(cmd, args, { cwd: repo, stdio: "inherit" });
  if (r.status !== 0) process.exit(r.status ?? 1);
};

if (!process.argv.includes("--no-build")) run("cargo", ["build", "--release", "-p", "ark-render"]);
if (!existsSync(dll)) {
  console.error(`no ${dll}`);
  process.exit(1);
}
const sha = createHash("sha256").update(readFileSync(dll)).digest("hex").slice(0, 16);
run("scp", ["-q", dll, "ark:/srv/ark/client/d3d11.dll.new"]);
run("ssh", ["ark", "mv -f /srv/ark/client/d3d11.dll.new /srv/ark/client/d3d11.dll && sha256sum /srv/ark/client/d3d11.dll | cut -c1-16"]);
console.log(`published d3d11.dll (${(statSync(dll).size / 1024).toFixed(0)} KB, sha256 ${sha})`);
