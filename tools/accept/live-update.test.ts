import { expect, test } from "bun:test";
import { publishedCode, swapped } from "./live-update.ts";

const digest = `sha256:${"ab".repeat(32)}`;
const files = (code: number) => [`payload-v${code}.dll`, `payload-v${code}.manifest.json`, "ark_symbols.bin"].map((name) => ({ name, digest }));

test("picks the code the in-game updater would: published, all three files pinned", () => {
  const rels = [
    { tag_name: "payload-v0.1.17", draft: false, prerelease: true, body: "bundle", assets: files(1017) },
    { tag_name: "v0.1.16", draft: false, prerelease: false, body: "", assets: [] },
    { tag_name: "payload-v0.1.16", draft: false, prerelease: true, body: "bundle", assets: files(1016) },
    { tag_name: "payload-v0.1.15", draft: false, prerelease: true, body: "x\nchannel: payload-only", assets: files(1015) },
  ];
  expect(publishedCode(rels)).toBe(1016);
  expect(publishedCode(rels.slice(0, 1))).toBeNull();
});

test("a swap counts only for the exact from -> to pair", () => {
  const log = "loader: hot-swapped payload v1014 -> v1015 (sha256 0123456789ab, 99 hooks, tag=standard) in 40 ms";
  expect(swapped(log, 1014, 1015)).toBe(true);
  expect(swapped(log, 1015, 1016)).toBe(false);
});
