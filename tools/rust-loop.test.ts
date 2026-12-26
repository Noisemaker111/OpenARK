import { describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { type LoopState, canonicalMapName, cmdServe, copySaveIsolated, saveFingerprint, stageFreshSave, copyServerExeForRun, defaultSavePath, detectContentDir, isReadyLine, parseRustLoopArgs, pidAlive, planAuditSteps, planCheckSteps, readState, removeState, serverArgs, serverBinPath, stateFile, writeState } from "./rust-loop.ts";

const scratch = () => mkdtempSync(join(tmpdir(), "rust-loop-"));
const no = () => false;

describe("CLI arg parsing", () => {

  test("check --test repeated/comma and --crate= form", () => {
    const p = parseRustLoopArgs(["check", "--test", "a", "--test=b,c", "--crate=ark-server-net"]);
    expect(p.check.tests).toEqual(["a", "b", "c"]);
    expect(p.check.crate).toBe("ark-server-net");
    expect(parseRustLoopArgs(["check", "--crate", "all"]).check.crate).toBe("all");
  });

  test("check rejects bad crate, unknown flags, missing values", () => {
    expect(() => parseRustLoopArgs(["check", "--crate", "nope"])).toThrow(/--crate must be/);
    expect(() => parseRustLoopArgs(["check", "--bogus"])).toThrow(/unknown flag "--bogus" for check/);
    expect(() => parseRustLoopArgs(["check", "--test"])).toThrow(/missing value for --test/);
  });

  test("audit --save forms", () => {
    expect(parseRustLoopArgs(["audit"]).audit.save).toBeUndefined();
    expect(parseRustLoopArgs(["audit", "--save", "x.ark"]).audit.save).toBe("x.ark");
    expect(parseRustLoopArgs(["audit", "--save=y.ark"]).audit.save).toBe("y.ark");
    expect(() => parseRustLoopArgs(["audit", "--map", "X"])).toThrow(/unknown flag/);
  });

  test("serve defaults and full overrides", () => {
    const d = parseRustLoopArgs(["serve"]).serve;
    expect(d).toEqual({ map: "TheIsland", port: 7891, queryPort: 27091, rconPort: 32391, noBuild: false, noPhysics: false, foreground: false });
    const p = parseRustLoopArgs(["serve", "--map", "Ragnarok", "--save", "s.ark", "--content", "c", "--port", "1", "--query-port=2", "--rcon-port", "3", "--no-build", "--no-physics", "--foreground"]).serve;
    expect(p).toEqual({ map: "Ragnarok", save: "s.ark", content: "c", port: 1, queryPort: 2, rconPort: 3, noBuild: true, noPhysics: true, foreground: true });
  });

  test("serve canonicalizes every cluster map spelling (Aberration->Aberration_P, Genesis2->Gen2)", () => {
    const cases: Array<[string, string]> = [
      ["TheIsland", "TheIsland"], ["the island", "TheIsland"],
      ["Ragnarok", "Ragnarok"], ["ragnarok", "Ragnarok"],
      ["Aberration", "Aberration_P"], ["aberration_p", "Aberration_P"], ["Aberration_P", "Aberration_P"],
      ["Extinction", "Extinction"],
      ["Genesis", "Genesis"], ["genesis part 1", "Genesis"],
      ["Gen2", "Gen2"], ["Genesis2", "Gen2"], ["genesis2", "Gen2"],
      ["MyCustomMap", "MyCustomMap"],
    ];
    for (const [input, want] of cases) {
      expect(canonicalMapName(input)).toBe(want);
      expect(parseRustLoopArgs(["serve", "--map", input]).serve.map).toBe(want);
    }
    expect(defaultSavePath("R", "Aberration")).toContain("Aberration_P.ark");
    expect(defaultSavePath("R", "Genesis2")).toContain("Gen2.ark");
  });

  test("copyServerExeForRun retries EBUSY (Windows exe lock after stop) then succeeds", async () => {
    let attempts = 0;
    const flaky = () => {
      attempts++;
      if (attempts < 3) { const e = new Error("locked") as NodeJS.ErrnoException; e.code = "EBUSY"; throw e; }
    };
    const n = await copyServerExeForRun("src", "dest", flaky, async () => {}, 5, 1);
    expect(n).toBe(3);
    expect(attempts).toBe(3);
    // Non-lock errors surface immediately; persistent locks surface after the budget.
    const enoent = () => { const e = new Error("gone") as NodeJS.ErrnoException; e.code = "ENOENT"; throw e; };
    await expect(copyServerExeForRun("src", "dest", enoent, async () => {}, 5, 1)).rejects.toThrow(/gone/);
    let lockedAttempts = 0;
    const alwaysLocked = () => { lockedAttempts++; const e = new Error("locked") as NodeJS.ErrnoException; e.code = "EBUSY"; throw e; };
    await expect(copyServerExeForRun("src", "dest", alwaysLocked, async () => {}, 3, 1)).rejects.toThrow(/locked/);
    expect(lockedAttempts).toBe(3);
  });

  test("serve rejects invalid ports and unknown flags", () => {
    expect(() => parseRustLoopArgs(["serve", "--port", "0"])).toThrow(/must be a port/);
    expect(() => parseRustLoopArgs(["serve", "--port", "99999"])).toThrow(/must be a port/);
    expect(() => parseRustLoopArgs(["serve", "--query-port", "abc"])).toThrow(/must be a port/);
    expect(() => parseRustLoopArgs(["serve", "--bogus"])).toThrow(/unknown flag "--bogus" for serve/);
  });

});

describe("tool names + plans", () => {

  test("check plan: wire_contract_audit wins when present; ark-server-net and all", () => {
    const root = scratch();
    try {
      const wireExists = (p: string) => p.endsWith("wire_contract_audit.rs");
      const steps = planCheckSteps({ tests: [], crate: "ark-server" }, { root, platform: "linux", exists: wireExists });
      expect(steps[0]!.argv).toContain("wire_contract_audit");
      expect(steps[0]!.argv[0]).toBe("cargo");

      const net = planCheckSteps({ tests: ["ignored_for_net"], crate: "ark-server-net" }, { root, platform: "win32", exists: no });
      expect(net[0]!.argv).toEqual(["cargo.exe", "test", "--manifest-path", "games/evolved/ark-server-net/Cargo.toml", "--profile", "fast", "--target-dir", "target", "--lib"]);
      expect(net[0]!.argv.join(" ")).not.toContain("ignored_for_net");

      const all = planCheckSteps({ tests: [], crate: "all" }, { root, platform: "win32", exists: no });
      expect(all.map((s) => s.name)).toEqual(["cargo-test-ark-movement", "cargo-test-ark-server", "cargo-test-ark-server-net", "wire-pdb-lint", "hygiene-check"]);
      // Outside the root workspace, with its suite in tests/: by manifest, without --lib.
      const movement = planCheckSteps({ tests: [], crate: "ark-movement" }, { root, platform: "win32", exists: no });
      expect(movement[0]!.argv).toEqual(["cargo.exe", "test", "--manifest-path", "games/evolved/ark-movement/Cargo.toml", "--profile", "fast", "--target-dir", "target"]);
    } finally { rmSync(root, { recursive: true, force: true }); }
  });

  test("audit plan: env passthrough and real_save_audit fallback mapping", () => {
    const root = scratch();
    try {
      const bare = planAuditSteps({}, { root, platform: "win32", exists: no });
      expect(bare).toHaveLength(1);
      expect(bare[0]!.argv).toEqual(["cargo.exe", "test", "--manifest-path", "games/evolved/ark-server/Cargo.toml", "--profile", "fast", "--target-dir", "target", "--test", "real_save_audit", "--", "--nocapture"]);
      expect(bare[0]!.env).toBeUndefined();

      const withSave = planAuditSteps({ save: join(root, "saves", "TheIsland.ark") }, { root, platform: "win32", exists: no });
      expect(withSave[0]!.argv).toContain("--ignored");
      expect(withSave[0]!.env?.OPENARK_AUDIT_SAVE).toBe(join(root, "saves", "TheIsland.ark"));
      expect(withSave[0]!.env?.OPENARK_AUDIT_SAVES_DIR).toBe(join(root, "saves"));
      expect(withSave[0]!.env?.OPENARK_AUDIT_ONLY).toBe("TheIsland.ark");

      const wire = planAuditSteps({ save: "w.ark" }, { root, platform: "linux", exists: (p) => p.endsWith("wire_contract_audit.rs") });
      expect(wire[0]!.argv).toEqual(["cargo", "test", "--manifest-path", "games/evolved/ark-server/Cargo.toml", "--profile", "fast", "--target-dir", "target", "--test", "wire_contract_audit", "--", "--nocapture"]);
      expect(wire[0]!.env?.OPENARK_AUDIT_SAVES_DIR).toBeUndefined();
      expect(wire[0]!.env?.OPENARK_AUDIT_SAVE).toBe(join(root,"w.ark"));
    } finally { rmSync(root, { recursive: true, force: true }); }
  });

  test("mod order and wire trace survive the local server launch", () => {
    const opts = parseRustLoopArgs(["serve", "--mods", "731604991,1404697612", "--trace", "wire.jsonl"]).serve;
    expect(serverArgs(opts, {})).toContain("-ActiveMods=731604991,1404697612");
    expect(serverArgs(opts, {})).toContain("--net-trace=wire.jsonl");
    expect(() => parseRustLoopArgs(["serve", "--mods", "12,,34"])).toThrow(/Workshop/);
  });

  test("serverArgs uses exact cli.rs flags on loopback isolated ports", () => {
    const serve = parseRustLoopArgs(["serve", "--no-physics"]).serve;
    expect(serverArgs(serve, { contentDir: "C:\\game\\Content", saveFile: "copy.ark", saveOut: "copy.ark", diagOut: "d.jsonl" })).toEqual([
      "TheIsland?listen", "--bind=127.0.0.1", "-Port=7891", "-QueryPort=27091", "-RCONPort=32391", "-NoBattlEye", "--no-steam-auth",
      "--content-dir=C:\\game\\Content", "--save-file=copy.ark", "--save-out=copy.ark", "--diag-out=d.jsonl", "--no-physics-submaps",
    ]);
    const bare = parseRustLoopArgs(["serve"]).serve;
    expect(serverArgs(bare, {})).toEqual([
      "TheIsland?listen", "--bind=127.0.0.1", "-Port=7891", "-QueryPort=27091", "-RCONPort=32391", "-NoBattlEye", "--no-steam-auth",
    ]);
    expect(serverBinPath("R", "win32")).toBe(join("R", "target", "fast", "ark-server.exe"));
    expect(serverBinPath("R", "linux")).toBe(join("R", "target", "fast", "ark-server"));
  });
});

describe("isolated save copy", () => {
  test("a fresh worktree cannot advertise a server the rig would reject", async () => {
    const root = mkdtempSync(join(tmpdir(), "missing-clone-"));
    try {
      for (const args of [[], ["--from-save", "missing.ark"]]) {
        const opts = parseRustLoopArgs(["serve", "--no-build", ...args]).serve;
        expect(await cmdServe(opts, root)).toBe(2);
        expect(existsSync(join(root, "target"))).toBe(false);
      }
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  test("copies .ark + .arkprofile/.arktribe siblings; source bytes and mtime untouched", () => {
    const root = scratch();
    try {
      const srcDir = join(root, "src");
      const destDir = join(root, "scratch", "TheIsland");
      mkdirSync(srcDir, { recursive: true });
      const ark = join(srcDir, "TheIsland.ark");
      writeFileSync(ark, "ARKBYTES");
      writeFileSync(join(srcDir, "7656119.arkprofile"), "PROFILE");
      writeFileSync(join(srcDir, "88.arktribe"), "TRIBE");
      writeFileSync(join(srcDir, "unrelated.txt"), "NOPE");
      writeFileSync(join(srcDir, "Backup.ark"), "BACKUP-SHOULD-NOT-COPY");
      const before = { bytes: readFileSync(ark, "utf8"), mtime: statSync(ark).mtimeMs };

      const r = copySaveIsolated(ark, destDir);
      expect(r.saveDest).toBe(join(destDir, "TheIsland.ark"));
      expect(r.copied.map((p) => p.split(/[\\/]/).pop()).sort()).toEqual(["7656119.arkprofile", "88.arktribe", "TheIsland.ark"]);
      expect(readFileSync(join(destDir, "TheIsland.ark"), "utf8")).toBe("ARKBYTES");
      expect(readFileSync(join(destDir, "7656119.arkprofile"), "utf8")).toBe("PROFILE");
      expect(readFileSync(join(destDir, "88.arktribe"), "utf8")).toBe("TRIBE");
      expect(existsSync(join(destDir, "unrelated.txt"))).toBe(false);
      expect(existsSync(join(destDir, "Backup.ark"))).toBe(false);
      // Mutating the scratch copy must not touch the source.
      writeFileSync(join(destDir, "TheIsland.ark"), "MUTATED");
      expect(readFileSync(ark, "utf8")).toBe(before.bytes);
      expect(statSync(ark).mtimeMs).toBe(before.mtime);
    } finally { rmSync(root, { recursive: true, force: true }); }
  });

  test("fresh captures never inherit earlier players and fingerprint the copied profile", () => {
    const root = scratch();
    try {
      const src = join(root,"src"), save = join(src,"TheIsland.ark");
      mkdirSync(src);
      writeFileSync(save,"world");
      writeFileSync(join(root,"stale.arkprofile"),"old");
      const first = stageFreshSave(save,root);
      expect(first.fixture.files).toBe(1);
      expect(existsSync(join(first.save,"..","stale.arkprofile"))).toBe(false);
      expect(stageFreshSave(save,root).fixture).toEqual(first.fixture);
      writeFileSync(join(src,"player.arkprofile"),"one");
      const second = stageFreshSave(save,root);
      expect(second.fixture.files).toBe(2);
      expect(saveFingerprint(save)).toEqual(second.fixture);
      writeFileSync(join(src,"group.ARKTRIBE"),"tribe");
      expect(saveFingerprint(save)).toEqual(stageFreshSave(save,root).fixture);
      expect(saveFingerprint(save)).not.toEqual(second.fixture);
      writeFileSync(join(src,"player.arkprofile"),"two");
      expect(stageFreshSave(save,root).fixture.sha256).not.toBe(second.fixture.sha256);
      expect(readFileSync(join(root,"stale.arkprofile"),"utf8")).toBe("old");
    } finally { rmSync(root,{recursive:true,force:true}); }
  });

  test("refuses copying onto itself and missing saves", () => {
    const root = scratch();
    try {
      const ark = join(root, "TheIsland.ark");
      writeFileSync(ark, "X");
      expect(() => copySaveIsolated(ark, root)).toThrow(/refusing to copy save onto itself/);
      expect(() => copySaveIsolated(join(root, "missing.ark"), join(root, "dest"))).toThrow(/save not found/);
    } finally { rmSync(root, { recursive: true, force: true }); }
  });

});

describe("content-dir auto-detection", () => {
  const local = "C:\\Users\\x\\AppData\\Local"; // public-leak: ok
  const stream = join(local, "OpenARK", "stream", "ShooterGame", "Content");
  const tinyDir = join(local, "OpenARK", "tiny", "ShooterGame", "Content");
  const only = (...ok: string[]) => (p: string) => ok.includes(p);

  test("OPENARK_CONTENT_DIR wins; then stream, then tiny", () => {
    expect(detectContentDir({ OPENARK_CONTENT_DIR: "E:\\env", LOCALAPPDATA: local }, only("E:\\env", stream, tinyDir), () => null)).toBe("E:\\env");
    expect(detectContentDir({ LOCALAPPDATA: local }, only(stream, tinyDir), () => null)).toBe(stream);
    expect(detectContentDir({ LOCALAPPDATA: local }, only(tinyDir), () => null)).toBe(tinyDir);
  });

  test("env dir that does not exist is skipped; tiny-folder.json convention honored", () => {
    expect(detectContentDir({ OPENARK_CONTENT_DIR: "E:\\gone", LOCALAPPDATA: local }, only(stream), () => null)).toBe(stream);
    const tinyContent = join("D:\\TinyARK", "ShooterGame", "Content");
    expect(detectContentDir({ LOCALAPPDATA: local }, only(tinyContent), () => "D:\\TinyARK")).toBe(tinyContent);
    expect(detectContentDir({ LOCALAPPDATA: local }, no, () => null)).toBeNull();
    expect(detectContentDir({}, no, () => null)).toBeNull();
  });
});

describe("timing summary + ready lines", () => {

  test("ready-line detection matches ark-server boot output only", () => {
    expect(isReadyLine("live_world_sync hydrate: structures=9 turrets=1")).toBe(true);
    expect(isReadyLine("ark-server [PASS] map=TheIsland boot=12.3ms")).toBe(true);
    expect(isReadyLine("ark-server error: something broke")).toBe(false);
    expect(isReadyLine("compiling ark-server v0.1.0")).toBe(false);
  });

});

describe("PID state round-trip", () => {
  test("write/read/remove state.json under scratch root", () => {
    const root = scratch();
    try {
      expect(readState(root)).toBeNull();
      const state: LoopState = {
        pid: process.pid,
        ports: { game: 7891, query: 27091, rcon: 32391 },
        map: "TheIsland",
        logPath: join(root, "target", "rust-loop-scratch", "TheIsland", "server.log"),
        startedAt: "2026-12-17T00:00:00.000Z",
        savePath: "copy.ark",
        contentDir: "C:\\Content",
        readyMs: 42,
      };
      writeState(root, state);
      expect(existsSync(stateFile(root))).toBe(true);
      expect(readState(root)).toEqual(state);
      // Corrupt state reads as null, never throws.
      writeFileSync(stateFile(root), "{nope");
      expect(readState(root)).toBeNull();
      writeState(root, state);
      expect(removeState(root)).toBe(true);
      expect(readState(root)).toBeNull();
      expect(removeState(root)).toBe(false);
    } finally { rmSync(root, { recursive: true, force: true }); }
  });

  test("pidAlive: self yes, spent/dead/invalid no", () => {
    expect(pidAlive(process.pid)).toBe(true);
    const p = Bun.spawnSync([process.execPath, "-e", "0"]);
    expect(pidAlive(p.pid)).toBe(false);
    expect(pidAlive(0)).toBe(false);
    expect(pidAlive(-3)).toBe(false);
    expect(pidAlive(1.5)).toBe(false);
  });
});
