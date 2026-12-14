// Testmap dev verbs: argument parsing, the RCON give chain, remask's launch-script edit, status text,
// and that `testmap --help` and `vps help` name every verb cmdTestmapDev dispatches.
import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { vpsHelp } from "./help.ts";
import { privateTmpOverride, stripLocalUpFlags, TESTMAP_USAGE } from "./testmap.ts";
import {
  formatTestmapInfo,
  giveCommand,
  parseFleetArgs,
  parseListPlayers,
  parsePlayerId,
  parseSwapArgs,
  remaskScript,
  type TestmapInfo,
} from "./testmap-dev.ts";

const DEV_VERBS = [...readFileSync(new URL("./testmap-dev.ts", import.meta.url), "utf8").matchAll(/^\s*case "([a-z]+)":/gm)].map((m) => m[1]!);

describe("testmap dev verbs", () => {
  test("testmap --help and vps help testmap name every dev verb", () => {
    expect(DEV_VERBS.length).toBeGreaterThanOrEqual(10);
    for (const v of DEV_VERBS) {
      expect(TESTMAP_USAGE).toContain(`openark vps testmap ${v}`);
      expect(vpsHelp("testmap")).toContain(v);
    }
  });

  test("swap takes a name, a library and its options", () => {
    expect(parseSwapArgs(["s99", "livemods"])).toEqual({ name: "s99", kind: "livemods", opts: { profile: "--fast", handover: false, timeoutS: 120 } });
    const p = parseSwapArgs(["s99", "arkfix", "--release", "--handover", "--so", "/srv/ark/x.so"]);
    expect(typeof p !== "string" && p.opts).toEqual({ profile: "--release", handover: true, so: "/srv/ark/x.so", timeoutS: 120 });
    expect(parseSwapArgs(["s99", "panel"])).toContain("usage");
    expect(parseSwapArgs(["s99", "arkfix", "--bogus"])).toContain("unknown option");
  });

  test("give resolves the one player on the map and builds the admin command", () => {
    const listed = "0. Survivor One, 76561198999000002\n";
    expect(parseListPlayers(listed)).toEqual([{ name: "Survivor One", steamId: "76561198999000002" }]);
    expect(parseListPlayers("No Players Connected")).toEqual([]);
    expect(parsePlayerId("PlayerID: 401234567", "76561198999000002")).toBe("401234567");
    expect(parsePlayerId("401234567\n", "76561198999000002")).toBe("401234567");
    expect(parsePlayerId("76561198999000002", "76561198999000002")).toBeNull();
    expect(giveCommand("401", "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawMeat.PrimalItemConsumable_RawMeat", 5, 0, false)).toBe(
      `GiveItemToPlayer 401 "Blueprint'/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawMeat.PrimalItemConsumable_RawMeat'" 5 0 0`,
    );
    expect(giveCommand("401", "121", 1, 10, true)).toBe("GiveItemNumToPlayer 401 121 1 10 1");
  });

  test("remask rewrites ARKFIX_MASK before exec, and default removes it", () => {
    const dir = mkdtempSync(join(tmpdir(), "remask-"));
    try {
      const inner = "#!/bin/sh\nset -e\nexport ARKFIX_LIVEMODS='/x'\nexport ARKFIX_MASK='0'\nexec ./ShooterGameServer a\n";
      writeFileSync(join(dir, "run-inner.sh"), inner);
      writeFileSync(join(dir, "run.sh"), "#!/bin/sh\nexec /srv/ark/bin/ark supervise --testmap x\n");
      const run = (mask: string) => spawnSync("bash", ["-c", remaskScript(dir.replace(/\\/g, "/"), mask)], { encoding: "utf8" });
      expect(run("40").stdout.trim()).toBe("export ARKFIX_MASK='40'");
      const after = readFileSync(join(dir, "run-inner.sh"), "utf8");
      expect(after.match(/ARKFIX_MASK/g)!.length).toBe(1);
      expect(after.indexOf("ARKFIX_MASK='40'")).toBeLessThan(after.indexOf("exec ./ShooterGameServer"));
      // A supervised run.sh execs ark supervise, which reads run-inner.sh: it gets a mask line too, harmlessly.
      expect(run("default").stdout.trim()).toBe("ARKFIX_MASK default");
      expect(readFileSync(join(dir, "run-inner.sh"), "utf8")).not.toContain("ARKFIX_MASK");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("fleet names one testmap per mask and keeps the other up args", () => {
    const f = parseFleetArgs(["ab", "--owner", "w", "--masks", "stock=0,d=default", "--from-save", "TheIsland"]);
    expect(typeof f !== "string" && f).toEqual({ prefix: "ab", owner: "w", masks: [["stock", "0"], ["d", "default"]], upArgs: ["--from-save", "TheIsland"] });
    expect(parseFleetArgs(["ab", "--owner", "w", "--masks", "x=zz"])).toContain("tag=hex");
  });

  test("up: local flags are split off and /tmp overrides are refused before boot", () => {
    expect(stripLocalUpFlags(["up", "s", "--sim", "--owner", "w"])).toEqual({ sim: true, fromCheckout: false, rest: ["up", "s", "--owner", "w"] });
    expect(privateTmpOverride(["up", "s", "--arkfix", "/tmp/theri79/libarkfix.so"])).toBe("--arkfix /tmp/theri79/libarkfix.so");
    expect(privateTmpOverride(["up", "s", "--arkfix", "/srv/ark/testmaps/s/x.so"])).toBeNull();
  });

  test("status prints the join line, tick rate and each library against live", () => {
    const info: TestmapInfo = {
      name: "s99", state: "active", pid: 42, owner: "stage99", map: "TheIsland", dir: "/srv/ark/testmaps/s99", state_dir: "/srv/ark/testmaps/s99/state",
      game_port: 7821, query_port: 27042, rcon_port: 32353, server_password: "pw", admin_password: "adm", mods: [], source_save_map: null,
      save_dir_name: "TestMap_s99", log_file: "TestMap_s99.log", mask: "40", chained: false,
      libs: {
        arkfix: { file: "a".repeat(64), loaded: { sha256: "a".repeat(64), gen: 2 }, live: "b".repeat(64) },
        livemods: { file: "c".repeat(64), loaded: { sha256: "c".repeat(64), gen: 1 }, live: "c".repeat(64) },
      },
      tick: { hz: 3.0, target_hz: 120, age_s: 2, source: "telemetry-latest.json" },
      lease: { owner: "stage99", expires: new Date(Date.now() + 3600_000).toISOString() },
      stopped: null,
    };
    const text = formatTestmapInfo(info);
    expect(text).toContain("game join 147.135.6.166:27042 --password pw");
    expect(text).toContain("3.0 Hz (target 120)");
    expect(text).toContain("idle rate");
    expect(text).toContain(`arkfix    ${"a".repeat(12)} gen 2 (live runs ${"b".repeat(12)})`);
    expect(text).toContain(`livemods  ${"c".repeat(12)} gen 1 = live`);
    expect(text).toContain("mask:     40");
  });
});
