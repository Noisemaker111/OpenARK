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

  test("runPlayPreflight defaults to bare-metal 147.135.6.166:7877 (RCON 27120, modsync 8790), detects INI issues + ghost session + runs modsync", async () => {
    const tmp = mkdtempSync(path.join(os.tmpdir(), "asa-play-test-"));
    try {
      const iniPath = path.join(tmp, "GameUserSettings.ini");
      const modsOutDir = path.join(tmp, "mods");
      writeFileSync(iniPath, "bEnableFluidInteraction=False\r\nFoliageInteractionDistance=0.01\r\n");

      const sentCmds: string[] = [];
      const rconTargets: string[] = [];
      const rconExec = async (o: { host: string; port: number; command: string }) => {
        rconTargets.push(`${o.host}:${o.port}`);
        sentCmds.push(o.command);
        return { reply: "0. Jon, 0002f4b5802f4f83a856cba1ac06ed5f", ms: 4.2 };
      };
      const modsyncCalls: string[][] = [];
      const modsyncExec = async (argv: string[]) => {
        modsyncCalls.push(argv);
        return {
          exitCode: 0,
          stdout: JSON.stringify({ event: "sync_complete", mods: 2, files_downloaded: 1 }) + "\n",
          stderr: "",
        };
      };

      // Dry-run: defaults to bare-metal 147.135.6.166:7877, reads ListPlayers, does NOT kick, does NOT modify INI, does NOT invoke modsync
      const dryOpts = parsePlayArgs(["--gus-ini", iniPath, "--mods-dir", modsOutDir, "--fix-ini", "--dry-run"]);
      const dryRep = await runPlayPreflight(dryOpts, {
        desktopName: "Default",
        localClientRunning: false,
        rconExec,
        modsyncExec,
      });
      expect(dryRep.ok).toBe(true);
      expect(dryRep.resolvedGameHost).toBe("147.135.6.166:7877");
      expect(dryRep.resolvedRconTarget).toEqual({ host: "147.135.6.166", port: 27120 });
      expect(dryRep.resolvedModsyncUrl).toBe("http://147.135.6.166:8790");
      expect(dryRep.modsync.attempted).toBe(false);
      expect(dryRep.modsync.argv).toContain("http://147.135.6.166:8790");
      expect(dryRep.iniIssues.length).toBe(2);
      expect(dryRep.iniFixedKeys.length).toBe(0);
      expect(dryRep.kickedPlayers.length).toBe(0);
      expect(sentCmds).toEqual(["ListPlayers"]);
      expect(rconTargets).toEqual(["147.135.6.166:27120"]);
      expect(modsyncCalls.length).toBe(0);

      // Non-dry-run preflight on temp copy: fixes INI (with backup), runs ark-modsync sync, AND kicks stale ghost
      const liveOpts = parsePlayArgs(["--gus-ini", iniPath, "--mods-dir", modsOutDir, "--fix-ini"]);
      const liveRep = await runPlayPreflight(liveOpts, {
        desktopName: "Default",
        localClientRunning: false,
        rconExec,
        modsyncExec,
      });
      expect(liveRep.ok).toBe(true);
      expect(liveRep.modsync.attempted).toBe(true);
      expect(liveRep.modsync.ok).toBe(true);
      expect(liveRep.modsync.modsCount).toBe(2);
      expect(liveRep.modsync.filesDownloaded).toBe(1);
      expect(modsyncCalls.length).toBe(1);
      expect(modsyncCalls[0]).toContain("http://147.135.6.166:8790");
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

      // --no-modsync skips modsync cleanly
      const noModOpts = parsePlayArgs(["--gus-ini", iniPath, "--no-modsync", "--no-kick"]);
      const noModRep = await runPlayPreflight(noModOpts, {
        desktopName: "Default",
        localClientRunning: false,
        rconExec,
        modsyncExec,
      });
      expect(noModRep.modsync.attempted).toBe(false);
      expect(noModRep.modsync.skippedReason).toContain("--no-modsync");
      expect(modsyncCalls.length).toBe(1);

      // Hidden desktop refusal check
      const hiddenRep = await runPlayPreflight(dryOpts, {
        desktopName: "exebox-hidden-99",
        localClientRunning: false,
        rconExec,
        modsyncExec,
      });
      expect(hiddenRep.ok).toBe(false);
      expect(hiddenRep.blockedReason).toContain("exebox-hidden-99");
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});
