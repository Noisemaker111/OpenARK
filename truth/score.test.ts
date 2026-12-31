import { expect, test } from "bun:test";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { scenesOf } from "./score.ts";

const features = ["answers ServerCraftItem (station)", "answers ServerStartFire (crossbow)", "answers ServerStartFire (boss)", "answers ServerStartFire (walk)"];
const scenes = ["boss", "crafting", "crossbow", "station", "tame", "walk"];
const picks = (diff: string) => scenesOf(diff, features, scenes);

test("a change is played in the scenes its functions and changed lines name", () => {
  expect(picks("@@ -4 +4 @@ fn ArkServer.step_craft_queue(\n+    let n = 1")).toEqual(["crafting"]);
  expect(picks("@@ -4 +4 @@ fn f(\n-    if tamed { x }\n+    if taming { y }")).toEqual(["tame"]);
  expect(picks('@@ -4 +4 @@ fn f(\n+    "ServerCraftItem" => g()')).toEqual(["crafting", "station"]);
});

test("a request many scenes send, or no name at all, is played in the plain walk", () => {
  expect(picks('@@ -4 +4 @@ fn f(\n+    "ServerStartFire" => g()')).toEqual(["walk"]);
});

test("looking up a kept score key never builds the Rust scorer", () => {
  const tmp = mkdtempSync(join(tmpdir(), "server-score-key-"));
  try {
    const bin = join(tmp, "bin");
    const home = join(tmp, "home");
    const log = join(tmp, "tools.log");
    mkdirSync(bin, { recursive: true });
    mkdirSync(home, { recursive: true });
    writeFileSync(join(bin, "rustc"), `#!/bin/sh\necho rustc >> "${log}"\necho "rustc 1.0"\n`, { mode: 0o755 });
    writeFileSync(join(bin, "compute"), `#!/bin/sh
echo compute >> "${log}"
mkdir -p "$CARGO_TARGET_DIR/release"
printf '#!/bin/sh\\nexit 0\\n' > "$CARGO_TARGET_DIR/release/openark-server-truth"
chmod +x "$CARGO_TARGET_DIR/release/openark-server-truth"
`, { mode: 0o755 });
    const child = join(tmp, "child.ts");
    writeFileSync(child, `import { readFileSync } from "node:fs";
import { keptScore, scorer } from ${JSON.stringify(join(import.meta.dir, "score.ts"))};
const pack = { files: { a: "b" }, content: "c", stored: "d" };
const kept = keptScore("abc", pack);
const before = readFileSync(${JSON.stringify(log)}, "utf8").trim().split("\\n").filter(Boolean);
const built = scorer();
console.log(JSON.stringify({ kept, built, before }));
`);
    const res = Bun.spawnSync([process.execPath, child], {
      env: { ...process.env, HOME: home, PATH: `${bin}:${process.env.PATH}` },
      stdout: "pipe",
      stderr: "pipe",
    });
    expect(res.exitCode, res.stderr.toString()).toBe(0);
    const { kept, built, before } = JSON.parse(res.stdout.toString()) as { kept: string; built: string; before: string[] };
    expect(kept).toContain("/scores/abc-");
    expect(existsSync(built)).toBe(true);
    expect(before).toContain("rustc");
    expect(before).not.toContain("compute");
    const calls = readFileSync(log, "utf8").trim().split("\n");
    expect(calls).toContain("compute");
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});
