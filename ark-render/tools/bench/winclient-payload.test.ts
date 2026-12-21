import { afterEach, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { benchWithJoin, cleanWin64Artifacts, keepArtifacts, RUN_UI_DIR, UI_DUMP_DIR } from "./winclient-payload.ts";

let dir = "";
afterEach(() => dir && rmSync(dir, { recursive: true, force: true }));

describe("winclient run artifacts", () => {
  test("a run keeps the payload's ui-dump JSONs as ui/<name>.json and the next run starts without them", () => {
    dir = mkdtempSync(join(tmpdir(), "winclient-payload-"));
    const win64 = join(dir, "Win64");
    const out = join(dir, "run");
    mkdirSync(join(win64, UI_DUMP_DIR), { recursive: true });
    writeFileSync(join(win64, UI_DUMP_DIR, "wheel.json"), '{"schema":"openark.ui-dump/1"}');
    writeFileSync(join(win64, UI_DUMP_DIR, "phone.json.tmp"), "half written");
    writeFileSync(join(win64, "ark-bench-results.txt"), "result x\n");

    keepArtifacts(win64, out);
    expect(readFileSync(join(out, RUN_UI_DIR, "wheel.json"), "utf8")).toBe('{"schema":"openark.ui-dump/1"}');
    expect(existsSync(join(out, RUN_UI_DIR, "phone.json.tmp"))).toBe(false);
    expect(existsSync(join(out, "ark-bench-results.txt"))).toBe(true);

    cleanWin64Artifacts(win64);
    expect(existsSync(join(win64, UI_DUMP_DIR))).toBe(false);
    expect(existsSync(join(win64, "ark-bench-results.txt"))).toBe(false);
  });
});

describe("where a client script joins", () => {
  test("the join comes first, or at the script's {join} line so menu clicks run before it", () => {
    expect(benchWithJoin("spawn\r\nquit\r\n", "join 127.0.0.1:7777?Password=", "pw")).toBe("join 127.0.0.1:7777?Password=\ncmd EnableCheats pw\nspawn\nquit\n");
    expect(benchWithJoin("wait-menu\nclick servers\nclose\n{join}\nspawn\n", "join x", "pw")).toBe("wait-menu\nclick servers\nclose\njoin x\ncmd EnableCheats pw\nspawn\n");
    expect(() => benchWithJoin("{join}\n{join}\n", "join x", "pw")).toThrow("one {join} line");
  });
});
