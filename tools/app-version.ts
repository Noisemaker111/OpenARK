#!/usr/bin/env bun
// A full release is tagged with the app's own version: `OpenARK.exe --version` prints it and every installed app
// compares release tags against it, so the two can never differ.
//
//   bun tools/app-version.ts            prints APP_VERSION (vX.Y.Z)
//   bun tools/app-version.ts --newer    the same, and fails unless it is newer than every release and payload tag (publishing)
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { latestReleaseTag, parseVersionTag } from "./openark-ops.ts";

export const APP_VERSION_FILE = "openark-blood-ui/backend.blood";

export function appVersion(root: string): string {
  const m = /pub const APP_VERSION:\s*str\s*=\s*"([^"]+)"/.exec(readFileSync(join(root, APP_VERSION_FILE), "utf8"));
  if (!m || !parseVersionTag(m[1]!)) throw new Error(`${APP_VERSION_FILE} has no APP_VERSION "vX.Y.Z"`);
  return m[1]!;
}

/** Throws unless `tag` is newer than `latest` (the highest existing release tag). */
export function requireNewerThanReleased(tag: string, latest: string | null): void {
  if (!latest) return;
  if (tag === latest || latestReleaseTag([tag, latest]) !== tag) {
    throw new Error(`APP_VERSION ${tag} is not newer than the released ${latest}: raise it in ${APP_VERSION_FILE}`);
  }
}

if (import.meta.main) {
  const root = resolve(import.meta.dir, "..");
  const tag = appVersion(root);
  if (process.argv.includes("--newer")) {
    const git = Bun.spawnSync(["git", "tag", "--list", "v*", "payload-v*"], { cwd: root });
    if (git.exitCode !== 0) throw new Error(`git tag failed: ${git.stderr.toString().trim()}`);
    requireNewerThanReleased(tag, latestReleaseTag(git.stdout.toString().split(/\r?\n/).map((t) => t.replace(/^payload-/, ""))));
  }
  console.log(tag);
}
