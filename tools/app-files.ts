#!/usr/bin/env bun
// OpenARK.exe as a build carries it: the exe, the native client it downloads, and the signed players' files.
//
//   bun tools/app-files.ts stamp vX.Y.Z    writes the build's version into the app's sources before GitHub compiles them
//
// The app compares release tags with its own version and refuses an exe that reports another, so both are the build's one number.
import { existsSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { sha256File } from "./kit/fs.ts";
import { versionCode } from "./release-version.ts";

const APP_VERSION_FILE = "openark-blood-ui/backend.blood";
/** Installed apps refuse a larger one (`installer/src/releases.rs`, `openark-blood-ui/https_api.blood`). */
export const MAX_EXE = 64 * 1024 * 1024;

export function appVersion(root: string): string {
  const v = /pub const APP_VERSION:\s*str\s*=\s*"([^"]+)"/.exec(readFileSync(join(root, APP_VERSION_FILE), "utf8"))?.[1];
  if (!v) throw new Error(`${APP_VERSION_FILE} has no APP_VERSION`);
  return v;
}

export function stampedVersion(source: string, version: string): string {
  versionCode(version);
  const next = source.replace(/(pub const APP_VERSION:\s*str\s*=\s*")[^"]+"/, `$1${version}"`);
  if (!next.includes(`APP_VERSION: str = "${version}"`)) throw new Error(`${APP_VERSION_FILE} has no APP_VERSION to set`);
  return next;
}

/** Checks `dir` (OpenARK.exe and the client, as package-release.ps1 leaves them) against the build it is for, and returns the
 *  files of the app's release. */
export function appFilesFor(dir: string, players: string, build: { version: string; commit: string }): string[] {
  const at = (name: string) => join(dir, name);
  for (const name of ["OpenARK.exe", "blood-ark-client.exe", "wgpu_native.dll", "CLIENT-SHA256SUMS.txt", "version.txt", "source-commit.txt"]) {
    if (!existsSync(at(name))) throw new Error(`the app's build left no ${name}`);
  }
  const said = readFileSync(at("version.txt"), "utf8").trim();
  if (said !== `OpenARK ${build.version}`) throw new Error(`OpenARK.exe says it is "${said}", not ${build.version}`);
  const commit = readFileSync(at("source-commit.txt"), "utf8").trim();
  if (commit !== build.commit) throw new Error(`OpenARK.exe was built from ${commit}, not ${build.commit}`);
  for (const line of readFileSync(at("CLIENT-SHA256SUMS.txt"), "utf8").trim().split("\n")) {
    const [sha, name] = line.trim().split(/\s+/);
    if (!name || !existsSync(at(name)) || sha256File(at(name)) !== sha) throw new Error(`the native client is not the one OpenARK.exe knows: ${line}`);
  }
  const { size } = statSync(at("OpenARK.exe"));
  if (size > MAX_EXE) throw new Error(`OpenARK.exe is ${(size / 1e6).toFixed(1)} MB; installed apps take at most ${(MAX_EXE / 1e6).toFixed(1)} MB`);
  const exe = readFileSync(at("OpenARK.exe"));
  // The exe ends in this build's own players' files (package-release.ps1), so it installs them offline.
  const bundle = readFileSync(join(players, `openark-bundle-v${versionCode(build.version)}.zip`));
  if (!exe.subarray(exe.length - bundle.length - 24, exe.length - 24).equals(bundle)) throw new Error("OpenARK.exe carries other players' files than this build");

  const sha = sha256File(at("OpenARK.exe"));
  const named = `OpenARK-${build.version}.exe`;
  writeFileSync(at(named), exe);
  writeFileSync(at("OpenARK.exe.sha256"), `${sha}  OpenARK.exe\n`);
  writeFileSync(at(`${named}.sha256`), `${sha}  ${named}\n`);
  // The download page sends installed apps here (site/_redirects).
  writeFileSync(at("version.json"), `${JSON.stringify({ tag: build.version, asset: named, sha256: sha, size }, null, 2)}\n`);
  return [
    ...["OpenARK.exe", named, "OpenARK.exe.sha256", `${named}.sha256`, "blood-ark-client.exe", "wgpu_native.dll", "CLIENT-SHA256SUMS.txt", "source-commit.txt", "version.json"].map(at),
    // Installed game loaders read these from the newest release.
    join(players, "ark-payload.dll"),
    join(players, "ark-payload.manifest.json"),
  ];
}

if (import.meta.main) {
  const [verb, version] = process.argv.slice(2);
  if (verb !== "stamp" || !version) {
    console.error("usage: bun tools/app-files.ts stamp vX.Y.Z");
    process.exit(2);
  }
  const path = join(resolve(import.meta.dir, ".."), APP_VERSION_FILE);
  writeFileSync(path, stampedVersion(readFileSync(path, "utf8"), version));
}
