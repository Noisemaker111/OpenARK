import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { clearStaleProbe, recordInReceipt } from "./dev";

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

test("staging with ARK closed clears a probe left by a launch closed mid-probe", () => {
  const pdir = mkdtempSync(join(tmpdir(), "dev-probe-"));
  writeFileSync(join(pdir, "state.json"), JSON.stringify({ highest_version: 1015, active_version: 1013, prev_version: 1013, pending_probe: 1015, failed_versions: [1014, 1015] }));
  expect(clearStaleProbe(pdir, 1015)).toBe(true);
  const st = JSON.parse(readFileSync(join(pdir, "state.json"), "utf8"));
  expect(st).toMatchObject({ pending_probe: 0, active_version: 1015, prev_version: 1013, failed_versions: [1014] });
  expect(clearStaleProbe(pdir, 1015)).toBe(false);
});
