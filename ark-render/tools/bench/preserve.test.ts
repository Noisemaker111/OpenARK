// preserve.test.ts — Offline tests proving pre-existing d3d11.dll and ark-payload/ are never deleted or corrupted by bench runs.
import { afterAll, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { PAYLOAD_BACKUP_NAME, restoreExistingLoader, snapshotExistingLoader } from "./preserve.ts";

const tmpRoot = mkdtempSync(path.join(os.tmpdir(), "ark-preserve-test-"));

afterAll(() => {
  rmSync(tmpRoot, { recursive: true, force: true });
});

describe("bench loader & payload preservation", () => {
  test("leaves existing v1 d3d11.dll untouched and atomically backups/restores ark-payload/", () => {
    const bin = path.join(tmpRoot, "case1-bin");
    const stateFile = path.join(tmpRoot, "case1-state.json");
    mkdirSync(path.join(bin, "ark-payload", "map-cache"), { recursive: true });
    writeFileSync(path.join(bin, "d3d11.dll"), "JON_V1_SIGNED_LOADER_BYTES");
    writeFileSync(path.join(bin, "ark-payload", "state.json"), '{"active_version":13}');
    writeFileSync(path.join(bin, "ark-payload", "map-cache", "island.bin"), "CACHE");

    const st = snapshotExistingLoader(bin, stateFile, { replaceDll: false, keepPayload: false });
    expect(st.keepExistingD3d11).toBe(true);
    expect(st.d3d11Backup).toBeNull();
    expect(st.payloadBackup).toBe(PAYLOAD_BACKUP_NAME);
    expect(readFileSync(path.join(bin, "d3d11.dll"), "utf8")).toBe("JON_V1_SIGNED_LOADER_BYTES");
    expect(existsSync(path.join(bin, "ark-payload"))).toBe(false);
    expect(existsSync(path.join(bin, PAYLOAD_BACKUP_NAME, "state.json"))).toBe(true);

    // Simulate bench run staging temporary local payload.
    mkdirSync(path.join(bin, "ark-payload"), { recursive: true });
    writeFileSync(path.join(bin, "ark-payload", "payload-v9000000000000.dll"), "TEMP_TEST_PAYLOAD");

    const restored = restoreExistingLoader(bin, stateFile);
    expect(restored).toBe(true);
    expect(readFileSync(path.join(bin, "d3d11.dll"), "utf8")).toBe("JON_V1_SIGNED_LOADER_BYTES");
    expect(readFileSync(path.join(bin, "ark-payload", "state.json"), "utf8")).toBe('{"active_version":13}');
    expect(readFileSync(path.join(bin, "ark-payload", "map-cache", "island.bin"), "utf8")).toBe("CACHE");
    expect(existsSync(path.join(bin, "ark-payload", "payload-v9000000000000.dll"))).toBe(false);
    expect(existsSync(stateFile)).toBe(false);
  });

  test("backs up and restores d3d11.dll when --dll explicitly replaces it, and recovers after crash", () => {
    const bin = path.join(tmpRoot, "case2-bin");
    const stateFile = path.join(tmpRoot, "case2-state.json");
    mkdirSync(bin, { recursive: true });
    writeFileSync(path.join(bin, "d3d11.dll"), "ORIG_LOADER");

    const st = snapshotExistingLoader(bin, stateFile, { replaceDll: true, keepPayload: false });
    expect(st.keepExistingD3d11).toBe(false);
    expect(st.d3d11Backup).not.toBeNull();
    writeFileSync(path.join(bin, "d3d11.dll"), "TEMP_CUSTOM_DLL");

    // Simulate crash before cleanup: next snapshot recovers ORIG_LOADER first.
    const st2 = snapshotExistingLoader(bin, stateFile, { replaceDll: false, keepPayload: false });
    expect(st2.keepExistingD3d11).toBe(true);
    expect(readFileSync(path.join(bin, "d3d11.dll"), "utf8")).toBe("ORIG_LOADER");

    restoreExistingLoader(bin, stateFile);
    expect(readFileSync(path.join(bin, "d3d11.dll"), "utf8")).toBe("ORIG_LOADER");
  });

  test("cleans up staged d3d11.dll and ark-payload/ when none existed beforehand", () => {
    const bin = path.join(tmpRoot, "case3-bin");
    const stateFile = path.join(tmpRoot, "case3-state.json");
    mkdirSync(bin, { recursive: true });

    const st = snapshotExistingLoader(bin, stateFile, { replaceDll: false, keepPayload: false });
    expect(st.keepExistingD3d11).toBe(false);
    expect(st.payloadBackup).toBeNull();

    writeFileSync(path.join(bin, "d3d11.dll"), "STAGED_LOADER");
    mkdirSync(path.join(bin, "ark-payload"), { recursive: true });
    writeFileSync(path.join(bin, "ark-payload", "temp.dll"), "TEMP");

    restoreExistingLoader(bin, stateFile);
    expect(existsSync(path.join(bin, "d3d11.dll"))).toBe(false);
    expect(existsSync(path.join(bin, "ark-payload"))).toBe(false);
  });
});
