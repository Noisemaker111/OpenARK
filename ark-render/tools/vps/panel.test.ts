import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { packDeltaFiles } from "../lib/ssh.ts";
import {
  bloodPanelBuildArgs,
  buildAndStageBloodPanel,
  builtinModSyncScript,
  discoverBuiltinMods,
  installRestoreTool,
  panelInstallScript,
  panelUploadScript,
  parseBuiltinModSync,
  parsePanelArgs,
  parsePanelInstall,
} from "./panel.ts";

const REPO_ROOT = resolve(import.meta.dir, "..", "..", "..");

describe("vps panel args and install script", () => {
  test("parsePanelArgs supports --bin, --panel-bin, and --dry-run", () => {
    expect(parsePanelArgs(["--bin", "/g/ark", "--panel-bin", "/p/openark-panel", "--dry-run"])).toEqual({
      bin: "/g/ark",
      panelBin: "/p/openark-panel",
      dryRun: true,
    });
    expect(parsePanelArgs(["--bin", "/g/ark"])).toEqual({ bin: "/g/ark", dryRun: false });
    expect(() => parsePanelArgs(["--panel-bin"])).toThrow(/panel --panel-bin/);
    expect(() => parsePanelArgs(["--panel-bin", "--dry-run"])).toThrow(/panel --panel-bin/);
    expect(() => parsePanelArgs(["--panel-bin", "openark-panel"])).toThrow(/panel --panel-bin/);
  });

  test("panelInstallScript installs openark-panel + ark + arkswarm, verifies MainPID against openark-panel, and rolls back all three", () => {
    const script = panelInstallScript("/p/openark-panel", "/g/ark", "/g/arkswarm", false, "abc123456789");
    expect(script).toContain('new_panel=\'/p/openark-panel\'');
    expect(script).toContain('new_ark=\'/g/ark\'');
    expect(script).toContain('sw=\'/g/arkswarm\'');
    expect(script).toContain('newh=$(sha256sum "$new_panel" | cut -c1-64)');
    expect(script).toContain('oldh=$( [ -f "$A/bin/openark-panel" ] && sha256sum "$A/bin/openark-panel" | cut -c1-64 || echo -)');
    // Backup all three
    expect(script).toContain('$A/releases/openark-panel.prev');
    expect(script).toContain('$A/releases/ark.prev');
    expect(script).toContain('$A/releases/arkswarm.prev');
    // Atomic install all three
    expect(script).toContain('install -m 755 "$new_panel" "$A/bin/openark-panel.new" && mv "$A/bin/openark-panel.new" "$A/bin/openark-panel"');
    expect(script).toContain('install -m 755 "$new_ark" "$A/bin/ark.new" && mv "$A/bin/ark.new" "$A/bin/ark"');
    expect(script).toContain('install -m 755 "$sw" "$A/bin/arkswarm.new" && mv "$A/bin/arkswarm.new" "$A/bin/arkswarm"');
    // Verify MainPID exe matches new openark-panel sha256
    expect(script).toContain('[ "$(sha256sum /proc/$(systemctl show -p MainPID --value ark-panel)/exe 2>/dev/null | cut -c1-64)" = "$newh" ]');
    // Rollback restores all three
    expect(script).toContain('install -m 755 "$A/releases/openark-panel.prev" "$A/bin/openark-panel.rb" && mv "$A/bin/openark-panel.rb" "$A/bin/openark-panel"');
    expect(script).toContain('install -m 755 "$A/releases/ark.prev" "$A/bin/ark.rb" && mv "$A/bin/ark.rb" "$A/bin/ark"');
    expect(script).toContain('install -m 755 "$A/releases/arkswarm.prev" "$A/bin/arkswarm.rb" && mv "$A/bin/arkswarm.rb" "$A/bin/arkswarm"');
  });

  test("parsePanelInstall parses OK, SAME, ROLLED_BACK, and failure", () => {
    const a = "a".repeat(64);
    const b = "b".repeat(64);
    expect(parsePanelInstall(`PANEL_OK ${a} ${b} 520\n`)).toEqual({
      state: "installed",
      oldHash: a,
      newHash: b,
      restartMs: 520,
      detail: "",
    });
    expect(parsePanelInstall(`PANEL_SAME ${b} ${b}\n`).state).toBe("same");
    expect(parsePanelInstall(`err\nPANEL_ROLLED_BACK ${a} ${b}\n`).state).toBe("rolled-back");
    expect(parsePanelInstall("unexpected output").state).toBe("failed");
  });
});

describe("Blood openark-panel build and upload", () => {
  test("bloodPanelBuildArgs targets x86_64-unknown-linux-gnu from blood/ workspace and pulls build/openark-panel", () => {
    const args = bloodPanelBuildArgs("/tmp/out/openark-panel");
    expect(args).toEqual([
      "blood",
      "--pull",
      "build/openark-panel:/tmp/out/openark-panel",
      "--",
      "build",
      "openark_panel.main",
      "--release",
      "--target",
      "x86_64-unknown-linux-gnu",
      "-o",
      "build/openark-panel",
    ]);
  });

  test("buildAndStageBloodPanel rejects non-ELF output and uploads valid ELF with SHA-256 check", async () => {
    const tmp = mkdtempSync(join(tmpdir(), "panel-build-test-"));
    try {
      const elfBytes = Buffer.concat([Buffer.from([0x7f, 0x45, 0x4c, 0x46]), Buffer.from("fake-elf-body")]);
      const sha = createHash("sha256").update(elfBytes).digest("hex");
      const sshCalls: string[] = [];

      const res = await buildAndStageBloodPanel({
        repoRoot: tmp,
        label: () => "unit-1",
        say: () => {},
        runBloodT3: async (args) => {
          const pullArg = args[args.indexOf("--pull") + 1]!;
          const outPath = pullArg.slice("build/openark-panel:".length);
          mkdirSync(resolve(outPath, ".."), { recursive: true });
          writeFileSync(outPath, elfBytes);
          return { code: 0, log: "ok" };
        },
        runSsh: async (cmd) => {
          sshCalls.push(cmd);
          if (sshCalls.length === 1) return { status: 0, stdout: "", stderr: "" };
          return { status: 0, stdout: `${sha}  /remote/openark-panel\n`, stderr: "" };
        },
      });
      expect(res.sha256).toBe(sha);
      expect(res.panelBin).toContain(`panel-${sha.slice(0, 12)}/openark-panel`);
      expect(sshCalls.length).toBe(2);
      expect(sshCalls[1]).toBe(panelUploadScript(res.panelBin));

      // Non-ELF output is rejected before any SSH upload.
      let nonElfSshCalled = false;
      await expect(
        buildAndStageBloodPanel({
          repoRoot: tmp,
          label: () => "unit-2",
          say: () => {},
          runBloodT3: async (args) => {
            const pullArg = args[args.indexOf("--pull") + 1]!;
            const outPath = pullArg.slice("build/openark-panel:".length);
            mkdirSync(resolve(outPath, ".."), { recursive: true });
            writeFileSync(outPath, Buffer.from("MZ-windows-pe"));
            return { code: 0, log: "ok" };
          },
          runSsh: async () => {
            nonElfSshCalled = true;
            return { status: 0, stdout: "", stderr: "" };
          },
        }),
      ).rejects.toThrow(/not a Linux ELF executable/);
      expect(nonElfSshCalled).toBe(false);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

describe("ark-restore install", () => {
  test("goes to /srv/ark/bin in one move, and a failed upload is an error", async () => {
    const tmp = mkdtempSync(join(tmpdir(), "restore-build-test-"));
    const elf = Buffer.concat([Buffer.from([0x7f, 0x45, 0x4c, 0x46]), Buffer.from("restore")]);
    const sha = createHash("sha256").update(elf).digest("hex");
    const run = (stdout: string, calls: string[] = []) =>
      installRestoreTool({
        repoRoot: tmp,
        label: () => "unit",
        runBloodT3: async (args) => {
          expect(args[0]).toBe(".");
          expect(args).toContain("blood_ark_restore.main");
          writeFileSync(args[args.indexOf("--pull") + 1]!.slice("build/ark-restore:".length), elf);
          return { code: 0, log: "ok" };
        },
        runSsh: async (cmd) => {
          calls.push(cmd);
          return { status: 0, stdout, stderr: "" };
        },
      });
    try {
      const calls: string[] = [];
      expect((await run(`${sha}  /srv/ark/bin/ark-restore\n`, calls)).sha256).toBe(sha);
      expect(calls).toEqual([panelUploadScript("/srv/ark/bin/ark-restore")]);
      await expect(run("no space left")).rejects.toThrow(/not installed: no space left/);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});

describe("built-in mod discovery and atomic sync", () => {
  test("discoverBuiltinMods finds Dino Books 999000095 from BUILTIN_MODS_JSON", () => {
    const mods = discoverBuiltinMods(REPO_ROOT);
    const dinoBooks = mods.find((m) => m.id === "999000095");
    expect(dinoBooks).toBeDefined();
    expect(dinoBooks!.serverFiles).toEqual(["999000095.mod", "999000095"]);
    expect(dinoBooks!.files.some((f) => f.rel === "999000095.mod")).toBe(true);
    expect(dinoBooks!.files.some((f) => f.rel === "999000095/mod.info")).toBe(true);
    expect(dinoBooks!.files.some((f) => f.rel === "999000095/modmeta.info")).toBe(true);
  });

  test("builtinModSyncScript syncs missing files, skips unchanged, cleans stale files, and honors dry-run", () => {
    const tmp = mkdtempSync(join(tmpdir(), "builtin-mod-sync-"));
    try {
      const modsRoot = join(tmp, "Content", "Mods");
      const [dinoBooks] = discoverBuiltinMods(REPO_ROOT);
      expect(dinoBooks).toBeDefined();
      const { buf } = packDeltaFiles(
        dinoBooks!.distDir,
        dinoBooks!.files.map((f) => f.rel),
      );

      const runLocal = (dryRun: boolean) => {
        const script = builtinModSyncScript(dinoBooks!, dryRun, modsRoot);
        // Extract the JS passed to `/usr/local/bin/bun -e '...'` and run it with local `bun`.
        const m = script.match(/^\/usr\/local\/bin\/bun -e '([\s\S]*)'$/);
        expect(m).not.toBeNull();
        const js = m![1]!.replace(/'\\''/g, "'");
        const r = spawnSync(process.execPath, ["-e", js], { input: buf });
        expect(r.status).toBe(0);
        return parseBuiltinModSync(r.stdout.toString("utf8"));
      };

      // 1. Dry-run when missing reports changed count and writes nothing.
      const dry = runLocal(true);
      expect(dry.state).toBe("dry-run");
      expect(dry.modId).toBe("999000095");
      expect(dry.count).toBe(dinoBooks!.files.length);
      expect(existsSync(join(modsRoot, "999000095.mod"))).toBe(false);

      // 2. Real sync installs all files atomically.
      const synced = runLocal(false);
      expect(synced).toEqual({ state: "synced", modId: "999000095", count: dinoBooks!.files.length, detail: "" });
      expect(readFileSync(join(modsRoot, "999000095.mod"))).toEqual(readFileSync(join(dinoBooks!.distDir, "999000095.mod")));

      // 3. Re-running when intact reports SAME.
      const same = runLocal(false);
      expect(same).toEqual({ state: "same", modId: "999000095", count: dinoBooks!.files.length, detail: "" });

      // 4. Corrupting a file or adding a stale file in 999000095/ triggers re-sync and removes the stale file.
      writeFileSync(join(modsRoot, "999000095.mod"), "corrupted");
      writeFileSync(join(modsRoot, "999000095", "stale.tmp"), "stale");
      const fixed = runLocal(false);
      expect(fixed.state).toBe("synced");
      expect(readFileSync(join(modsRoot, "999000095.mod"))).toEqual(readFileSync(join(dinoBooks!.distDir, "999000095.mod")));
      expect(existsSync(join(modsRoot, "999000095", "stale.tmp"))).toBe(false);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});
