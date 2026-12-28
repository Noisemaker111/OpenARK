import { afterEach, beforeEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { chmodSync, existsSync, linkSync, mkdirSync, mkdtempSync, readFileSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { asksFor, filesOf, modIsCurrent } from "./content-refresh.ts";

const windows = process.platform === "win32";
let at: string;
const put = (path: string, text: string) => (mkdirSync(dirname(join(at, path)), { recursive: true }), writeFileSync(join(at, path), text));
const read = (path: string) => readFileSync(join(at, path), "utf8");

/** Steam as DepotDownloader shows it: `steam/` is what it has. `trouble` makes a fetch bring one file and stop. */
const DOWNLOADER = `#!/usr/bin/env bash
set -euo pipefail
all="$*"; dir= list=
while [ $# -gt 0 ]; do case $1 in -dir) dir=$2; shift;; -filelist) list=$2; shift;; esac; shift; done
if [[ $all == *-manifest-only* ]]; then cp "$STEAM/list" "$dir/manifest_376031_1.txt"; exit; fi
echo fetch >>"$STEAM/calls"
while read -r f || [ -n "$f" ]; do
  [ -e "$STEAM/files/$f" ] || continue
  mkdir -p "$(dirname "$dir/$f")"; cp "$STEAM/files/$f" "$dir/$f"; echo "$f" >>"$STEAM/calls"
  if [ -e "$STEAM/trouble" ]; then cat "$STEAM/trouble"; exit 1; fi
done <"$list"
`;

function steamHas(files: Record<string, string>): void {
  const rows = Object.entries(files).map(([name, text]) => {
    put(`steam/files/${name}`, text);
    return `${String(text.length).padStart(14)} ${"1".padStart(6)} ${createHash("sha1").update(text).digest("hex")} ${"0".padStart(5)} ${name}`;
  });
  put("steam/list", ["Content Manifest for Depot 376031", "", "          Size Chunks File SHA                                 Flags Name", `${"0".padStart(14)} ${"0".padStart(6)} ${"0".repeat(40)} ${"40".padStart(5)} ShooterGame`, ...rows].join("\n"));
}

function refresh(...names: string[]): { code: number; said: string } {
  put("wanted", names.join("\n"));
  const r = Bun.spawnSync(["bash", join(import.meta.dir, "runner-content.sh")], {
    env: { ...process.env, STEAM: join(at, "steam"), ARK_DOWNLOADER: join(at, "downloader"), ARK_REFRESH: "1", ARK_SERVER_DIR: join(at, "server"), ARK_FILES: join(at, "wanted"), ARK_MODS: " " },
    stderr: "pipe",
  });
  return { code: r.exitCode, said: `${r.stdout}${r.stderr}` };
}
const calls = () => (existsSync(join(at, "steam/calls")) ? read("steam/calls").trim().split("\n") : []);

beforeEach(() => {
  at = mkdtempSync(join(tmpdir(), "content-refresh-"));
  put("downloader/DepotDownloader", DOWNLOADER);
  chmodSync(join(at, "downloader/DepotDownloader"), 0o755);
  steamHas({ "Content/a b.uasset": "first", "Content/c.uasset": "second", "Content/d.uasset": "third" });
  put("server/Content/a b.uasset", "first");
});
afterEach(() => rmSync(at, { recursive: true, force: true }));

test.skipIf(windows)("a list that asks for nothing new fetches nothing, and a longer one only what it adds", () => {
  expect(refresh("Content/a b.uasset").code).toBe(0);
  expect(calls()).toEqual([]);
  expect(refresh("Content/a b.uasset", "Content/c.uasset").code).toBe(0);
  expect(calls()).toEqual(["fetch", "Content/c.uasset"]);
  expect(read("server/Content/c.uasset")).toBe("second");
  expect(refresh("Content/a b.uasset", "Content/c.uasset").code).toBe(0);
  expect(calls().length).toBe(2);
});

test.skipIf(windows)("a file that is not what Steam lists is replaced, and an older pack's link to it is not written to", () => {
  put("server/Content/c.uasset", "secoNd");
  linkSync(join(at, "server/Content/c.uasset"), join(at, "older"));
  expect(refresh("Content/a b.uasset", "Content/c.uasset").code).toBe(0);
  expect(calls()).toEqual(["fetch", "Content/c.uasset"]);
  expect([read("server/Content/c.uasset"), read("older")]).toEqual(["second", "secoNd"]);
});

test.skipIf(windows)("a full disk leaves what was here, does not try again by itself, and the next run finishes", () => {
  put("steam/trouble", "System.IO.IOException: No space left on device");
  const cut = refresh("Content/a b.uasset", "Content/c.uasset", "Content/d.uasset");
  expect(cut.code).toBe(1);
  expect(cut.said).toContain("What was here is untouched");
  expect(calls().filter((c) => c === "fetch").length).toBe(1);
  expect(read("server/Content/a b.uasset")).toBe("first");
  expect(existsSync(join(at, "server/Content/c.uasset"))).toBe(false);
  rmSync(join(at, "steam/trouble"));
  expect(refresh("Content/a b.uasset", "Content/c.uasset", "Content/d.uasset").code).toBe(0);
  expect([read("server/Content/c.uasset"), read("server/Content/d.uasset")]).toEqual(["second", "third"]);
  expect(existsSync(join(at, "server.more")) || existsSync(join(at, "server.more.part"))).toBe(false);
});

test.skipIf(windows)("fetched bytes that are not what Steam lists never get in", () => {
  put("steam/files/Content/c.uasset", "broken");
  const bad = refresh("Content/a b.uasset", "Content/c.uasset");
  expect(bad.code).toBe(1);
  expect(bad.said).toContain("not what Steam lists");
  expect(existsSync(join(at, "server/Content/c.uasset"))).toBe(false);
});

test("Steam's list gives files and no folders, and a file list asks by name or by pattern", () => {
  steamHas({ "Content/a b.uasset": "first" });
  expect(filesOf(read("steam/list"))).toEqual([{ name: "Content/a b.uasset", size: 5, sha1: createHash("sha1").update("first").digest("hex") }]);
  const asks = asksFor("Content/x.umap\nregex:^Content/.*\\.uasset$\n");
  expect(["Content/x.umap", "Content/a b.uasset", "Config/y.ini"].map(asks)).toEqual([true, true, false]);
});

test("a mod is current when it was unpacked whole after its last change", () => {
  const mods = "server/ShooterGame/Content/Mods";
  put(`${mods}/7/mod.info`, "");
  expect(modIsCurrent(join(at, "server"), "7", 1000)).toBe(false);
  put(`${mods}/7.mod`, "");
  utimesSync(join(at, `${mods}/7.mod`), 2000, 2000);
  expect([1000, 3000].map((changed) => modIsCurrent(join(at, "server"), "7", changed))).toEqual([true, false]);
});
