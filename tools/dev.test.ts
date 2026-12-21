import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { clearStaleProbe, devOwnerConflict, parseSwapLog, postSwapHookFailures, recordInReceipt } from "./dev";

test("a payload dev overwrites at a shipped version code stays true in the Tiny receipt", () => {
  const root = mkdtempSync(join(tmpdir(), "dev-receipt-"));
  const win64 = join(root, "ShooterGame", "Binaries", "Win64");
  mkdirSync(join(win64, "ark-payload"), { recursive: true });
  const key = "shootergame/binaries/win64/ark-payload/payload-v1013.dll";
  const receipt = { files: { [key]: { rel_path: "ShooterGame/Binaries/Win64/ark-payload/payload-v1013.dll", sha256: "old", bytes: 1 } } };
  writeFileSync(join(root, ".ark-patcher-stream.json"), JSON.stringify(receipt));
  const bytes = Buffer.from("rebuilt payload");
  expect(recordInReceipt(win64, "ark-payload/payload-v1013.dll", bytes)).toContain("updated");
  const after = JSON.parse(readFileSync(join(root, ".ark-patcher-stream.json"), "utf8"));
  expect(after.files[key].sha256).toBe(createHash("sha256").update(bytes).digest("hex"));
  expect(recordInReceipt(win64, "ark-payload/payload-v1099.dll", bytes)).toContain("no receipt entry");
});

test("parseSwapLog fails fast on a versionless local swap REFUSED line", () => {
  const versionless = parseSwapLog("loader: local swap REFUSED: manifest sha256 mismatch\n", 1015, "abcdef123456");
  expect(versionless.result).toEqual({ kind: "refused", why: "manifest sha256 mismatch" });
  const versioned = parseSwapLog("loader: local swap REFUSED v1015: bad signature\n", 1015, "abcdef123456");
  expect(versioned.result).toEqual({ kind: "refused", why: "bad signature" });
  const otherVersion = parseSwapLog("loader: local swap REFUSED v1014: older swap\n", 1015, "abcdef123456");
  expect(otherVersion.result).toBeNull();
});

test("staging with ARK closed clears a probe left by a launch closed mid-probe", () => {
  const pdir = mkdtempSync(join(tmpdir(), "dev-probe-"));
  writeFileSync(join(pdir, "state.json"), JSON.stringify({ highest_version: 1015, active_version: 1013, prev_version: 1013, pending_probe: 1015, failed_versions: [1014, 1015] }));
  expect(clearStaleProbe(pdir, 1015)).toBe(true);
  const st = JSON.parse(readFileSync(join(pdir, "state.json"), "utf8"));
  expect(st).toMatchObject({ pending_probe: 0, active_version: 1015, prev_version: 1013, failed_versions: [1014] });
  expect(clearStaleProbe(pdir, 1015)).toBe(false);
});

test("rerunning dev on the bytes already swapped in counts as live, another version's skip does not", () => {
  const same = parseSwapLog("loader: local swap skipped: v1020 with the same bytes is already active\n", 1020, "7054ab4d9c88");
  expect(same.result).toMatchObject({ kind: "active", same: true });
  const older = parseSwapLog("loader: local swap skipped: v1020 is older than active v1021\n", 1020, "7054ab4d9c88");
  expect(older.result).toEqual({ kind: "skipped", why: "v1020 is older than active v1021" });
});

test("a hook that fails to attach after the swap fails the dev run (what the rig's hooks scenario caught)", () => {
  expect(postSwapHookFailures("[+1ms] map: hooked ToggleMap\n[+2ms] chat: hook failed: prologue mismatch at 0x1234\n")).toHaveLength(1);
  expect(postSwapHookFailures("[+1ms] map: hooked ToggleMap\n[+2ms] livemods: listening\n")).toEqual([]);
});

test("a dev run never silently replaces another checkout's recent build in the same game", () => {
  const now = Date.parse("2026-12-21T03:00:00Z");
  const theirs = { checkout: "C:/Users/you/Projects/OpenARK", branch: "main", note: "dev b07fe441+dirty", at: "2026-12-21T02:50:00Z" };
  const why = devOwnerConflict(theirs, "C:/Users/you/Projects/OpenARK-tame-summon", now, false);
  expect(why).toContain("dev b07fe441+dirty from C:/Users/you/Projects/OpenARK (main), staged 10 min ago");
  expect(devOwnerConflict(theirs, "C:/Users/you/Projects/OpenARK-tame-summon", now, true)).toBeNull();
  expect(devOwnerConflict(theirs, "c:/users/you/projects/openark", now, false)).toBeNull();
  expect(devOwnerConflict({ ...theirs, at: "2026-12-21T02:00:00Z" }, "C:/x", now, false)).toBeNull();
  expect(devOwnerConflict(null, "C:/x", now, false)).toBeNull();
});
