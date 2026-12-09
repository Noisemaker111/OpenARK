// play.test.ts — Offline unit tests for tools/play.ts (ZERO live ArkAscended.exe launches!).
import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  auditGameUserSettingsIni,
  evaluateDesktopVisibility,
  fixGameUserSettingsIniContent,
  parsePlayArgs,
  planStaleSessionKicks,
  runPlayPreflight,
} from "./play";

describe("tools/play.ts", () => {
  test("detects and repairs disabled fluid/foliage settings in GameUserSettings.ini", () => {
    const broken = [
      "[/Script/ShooterGame.ShooterGameUserSettings]",
      "sg.FoliageQuality=2",
      "bEnableFluidInteraction=False",
      "FoliageInteractionDistance=0.010000",
      "FoliageInteractionDistanceLimit=0.500000",
      "FoliageInteractionQuantityLimit=0.500000",
    ].join("\r\n");

    const issues = auditGameUserSettingsIni(broken);
    expect(issues.map((i) => i.key)).toEqual([
      "bEnableFluidInteraction",
      "FoliageInteractionDistance",
    ]);

    const { updated, fixedKeys } = fixGameUserSettingsIniContent(broken, issues);
    expect(fixedKeys).toEqual(["bEnableFluidInteraction", "FoliageInteractionDistance"]);
    expect(updated).toContain("bEnableFluidInteraction=True");
    expect(updated).toContain("FoliageInteractionDistance=1.000000");
    expect(auditGameUserSettingsIni(updated)).toEqual([]);
  });

  test("refuses hidden sandbox desktop launches unless --allow-hidden is passed", () => {
    const visible = evaluateDesktopVisibility("Default", false);
    expect(visible.allowed).toBe(true);
    expect(visible.isInteractiveDefault).toBe(true);

    const hiddenRefused = evaluateDesktopVisibility("exebox-sandbox-01", false);
    expect(hiddenRefused.allowed).toBe(false);
    expect(hiddenRefused.reason).toContain("exebox-sandbox-01");

    const hiddenAllowed = evaluateDesktopVisibility("exebox-sandbox-01", true);
    expect(hiddenAllowed.allowed).toBe(true);
  });

  test("plans stale ghost session kick only when local ArkAscended.exe is not running (unless --force-kick)", () => {
    const players = [{ index: 0, name: "Jon", playerId: "0002f4b5802f4f83a856cba1ac06ed5f" }];

    const ghostPlan = planStaleSessionKicks({
      players,
      playerId: "0002f4b5802f4f83a856cba1ac06ed5f",
      playerName: "Jon",
      localClientRunning: false,
      forceKick: false,
    });
    expect(ghostPlan.willKick.length).toBe(1);

    const activeLocalPlan = planStaleSessionKicks({
      players,
      playerId: "0002f4b5802f4f83a856cba1ac06ed5f",
      playerName: "Jon",
      localClientRunning: true,
      forceKick: false,
    });
    expect(activeLocalPlan.willKick.length).toBe(0);
    expect(activeLocalPlan.skippedReason).toContain("already running");
  });

  test("runPlayPreflight dry-run detects INI issues + ghost session without modifying files or kicking", async () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "asa-play-test-"));
    try {
      const iniPath = path.join(tmp, "GameUserSettings.ini");
      const cachePath = path.join(tmp, "gcp-status.json");
      writeFileSync(iniPath, "bEnableFluidInteraction=False\r\nFoliageInteractionDistance=0.01\r\n");
      writeFileSync(
        cachePath,
        JSON.stringify({ vms: [{ name: "ark-asa-server", ip: "35.212.87.112", status: "RUNNING" }] }),
      );

      const sentCmds: string[] = [];
      const rconExec = async (o: { command: string }) => {
        sentCmds.push(o.command);
        return { reply: "0. Jon, 0002f4b5802f4f83a856cba1ac06ed5f", ms: 4.2 };
      };

      // Dry-run: reads ListPlayers, does NOT kick, does NOT modify INI
      const dryOpts = parsePlayArgs(["--gus-ini", iniPath, "--fix-ini", "--dry-run"]);
      const dryRep = await runPlayPreflight(dryOpts, {
        desktopName: "Default",
        gcpCachePath: cachePath,
        localClientRunning: false,
        rconExec,
      });
      expect(dryRep.ok).toBe(true);
      expect(dryRep.resolvedGameHost).toBe("35.212.87.112:7777");
      expect(dryRep.iniIssues.length).toBe(2);
      expect(dryRep.iniFixedKeys.length).toBe(0);
      expect(dryRep.kickedPlayers.length).toBe(0);
      expect(sentCmds).toEqual(["ListPlayers"]);

      // Non-dry-run preflight on temp copy: fixes INI (with backup) AND kicks stale ghost
      const liveOpts = parsePlayArgs(["--gus-ini", iniPath, "--fix-ini"]);
      const liveRep = await runPlayPreflight(liveOpts, {
        desktopName: "Default",
        gcpCachePath: cachePath,
        localClientRunning: false,
        rconExec,
      });
      expect(liveRep.ok).toBe(true);
      expect(liveRep.iniIssues.length).toBe(0);
      expect(liveRep.iniFixedKeys).toEqual(["bEnableFluidInteraction", "FoliageInteractionDistance"]);
      expect(existsSync(`${iniPath}.asa-play-backup`)).toBe(true);
      expect(readFileSync(iniPath, "utf8")).toContain("bEnableFluidInteraction=True");
      expect(liveRep.kickedPlayers.length).toBe(1);
      expect(sentCmds).toEqual([
        "ListPlayers",
        "ListPlayers",
        "KickPlayer 0002f4b5802f4f83a856cba1ac06ed5f",
      ]);

      // Hidden desktop refusal check
      const hiddenRep = await runPlayPreflight(dryOpts, {
        desktopName: "exebox-hidden-99",
        gcpCachePath: cachePath,
        localClientRunning: false,
        rconExec,
      });
      expect(hiddenRep.ok).toBe(false);
      expect(hiddenRep.blockedReason).toContain("exebox-hidden-99");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});
