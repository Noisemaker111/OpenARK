// Git Bash path rewrites undone for the host, caller-relative local paths, vps put/logs scripts,
// `vps test --` splitting, install-into-a-dir, root workspace crates, and the live build's failing step.
import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { stripMsysPrefix, undoMsysPaths } from "../lib/ssh.ts";
import { installScript, splitTestArgs, targetSpec, testNamesRan } from "./build.ts";
import { callerPath, logsScript, msysToWin, parseLogsArgs, putScript } from "./host-files.ts";
import { describeLiveBuildFailure } from "./live.ts";

describe("Git Bash path rewrites", () => {
  test("the Git root maps back to / anywhere in an argument", () => {
    expect(stripMsysPrefix("C:/Program Files/Git/srv/ark/lm89/ark")).toBe("/srv/ark/lm89/ark");
    expect(stripMsysPrefix("--arkfix=C:/Program Files/Git/srv/ark/x.so")).toBe("--arkfix=/srv/ark/x.so");
    expect(stripMsysPrefix("nohup C:/Program Files/Git/srv/ark/lm89/ark run > C:/Program Files/Git/tmp/w.log")).toBe("nohup /srv/ark/lm89/ark run > /tmp/w.log");
    expect(stripMsysPrefix("C:\\Program Files\\Git\\srv\\ark")).toBe("/srv/ark");
    expect(stripMsysPrefix("C:/Program Files/Git")).toBe("/");
    expect(stripMsysPrefix("C:/Users/me/repo/file.txt")).toBe("C:/Users/me/repo/file.txt");
  });

  test("the local temp dir maps back to /tmp in host-bound text only", () => {
    const tmp = "C:/Users/Me/AppData/Local/Temp";
    expect(undoMsysPaths("cat C:/Users/Me/AppData/Local/Temp/a2s.log", tmp)).toBe("cat /tmp/a2s.log");
    expect(undoMsysPaths("cp x C:\\Users\\Me\\AppData\\Local\\Temp\\s99\\", tmp)).toBe("cp x /tmp/s99/");
    expect(undoMsysPaths("ls c:/users/me/appdata/local/temp", tmp)).toBe("ls /tmp");
    expect(undoMsysPaths("ls C:/Users/Me/AppData/Local/TempOther", tmp)).toBe("ls C:/Users/Me/AppData/Local/TempOther");
    expect(undoMsysPaths("echo '/srv/ark/x' | wc -c", tmp)).toBe("echo '/srv/ark/x' | wc -c");
  });
});

describe("caller-relative local paths", () => {
  test("Git Bash PWD wins, then this process's folder, then the repo root", () => {
    if (process.platform === "win32") expect(msysToWin("/c/Users/x")).toBe("C:/Users/x");
    const root = mkdtempSync(join(tmpdir(), "callerpath-"));
    try {
      mkdirSync(join(root, "ark-render"));
      writeFileSync(join(root, "probe.sh"), "echo\n");
      expect(callerPath("probe.sh", { mustExist: true, pwd: "", cwd: join(root, "ark-render") })).toBe(join(root, "probe.sh"));
      expect(callerPath("probe.sh", { pwd: root, cwd: join(root, "ark-render") })).toBe(join(root, "probe.sh"));
      expect(callerPath("C:/abs/x")).toBe("C:/abs/x");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

describe("vps put and vps logs", () => {
  test("put writes through a temp file and refuses a sha mismatch", () => {
    const dir = mkdtempSync(join(tmpdir(), "put-"));
    try {
      const dst = `${dir.replace(/\\/g, "/")}/sub/out.bin`;
      const ok = spawnSync("bash", ["-c", putScript(dst, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")], { input: "abc", encoding: "utf8" });
      if (ok.status === 127) return; // no sha256sum in this shell
      expect(ok.status).toBe(0);
      expect(readFileSync(join(dir, "sub", "out.bin"), "utf8")).toBe("abc");
      const bad = spawnSync("bash", ["-c", putScript(dst, "0".repeat(64))], { input: "xyz", encoding: "utf8" });
      expect(bad.status).toBe(3);
      expect(readFileSync(join(dir, "sub", "out.bin"), "utf8")).toBe("abc");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("logs picks the unit by name and follows with --until", () => {
    const o = parseLogsArgs(["wd1", "--grep", "handover ready", "-n", "50"]);
    expect(typeof o !== "string" && o).toMatchObject({ target: "wd1", grep: "handover ready", lines: 50 });
    const s = logsScript(o as Exclude<typeof o, string>);
    expect(s).toContain('UNIT="ark-test-$NAME.service"');
    expect(s).toContain('UNIT="ark-map@$M.service"');
    expect(s).toContain("grep -E -- 'handover ready'");
    const follow = logsScript(parseLogsArgs(["TheIsland", "--until", "saved", "--timeout", "30"]) as never);
    expect(follow).toContain("timeout 30 journalctl $SCOPE -u \"$UNIT\" -f -n0");
    expect(parseLogsArgs([])).toContain("usage");
    expect(parseLogsArgs(["a", "b"])).toContain("one map");
  });
});

describe("vps build and test", () => {
  test("after --, cargo's own flags go to cargo and the rest to the test binary", () => {
    expect(splitTestArgs(["--lib", "faults", "the_child_line"])).toEqual({ cargo: ["--lib"], binary: ["faults", "the_child_line"] });
    expect(splitTestArgs(["--test", "wire", "--features", "serde", "--nocapture"])).toEqual({ cargo: ["--test", "wire", "--features", "serde"], binary: ["--nocapture"] });
    expect(splitTestArgs(["--", "--lib"])).toEqual({ cargo: [], binary: ["--lib"] });
    expect(testNamesRan("test a::b ... ok\ntest c ... FAILED\ntest result: ok.")).toEqual(["a::b", "c"]);
  });

  test("panel is ark-panel, and repo-root crates build from their own manifest", () => {
    expect(targetSpec("panel").packages).toEqual(["ark-panel"]);
    const pkg = targetSpec("ark-package");
    expect(pkg.manifestPath).toBe("../games/evolved/ark-package/Cargo.toml");
    expect(pkg.paths).toContain("../Cargo.lock");
    expect(pkg.paths).toContain("../games/evolved/ue-archive/src");
    expect(targetSpec("ark-save").artifacts[0]!.file).toBe("arksave");
    expect(() => targetSpec("no-such-crate")).toThrow(/ark-package/);
  });

  test("--install-to a folder installs every artifact by its own name", () => {
    const dir = mkdtempSync(join(tmpdir(), "inst-"));
    try {
      const d = dir.replace(/\\/g, "/");
      writeFileSync(join(dir, "liba.so"), "A");
      writeFileSync(join(dir, "libb.so"), "B");
      const r = spawnSync("bash", ["-c", installScript(`${d}/out/`, [`${d}/liba.so`, `${d}/libb.so`])], { encoding: "utf8" });
      if (r.status === 127) return;
      expect(r.status).toBe(0);
      expect(readFileSync(join(dir, "out", "liba.so"), "utf8")).toBe("A");
      expect(readFileSync(join(dir, "out", "libb.so"), "utf8")).toBe("B");
      const f = spawnSync("bash", ["-c", installScript(`${d}/one.so`, [`${d}/libb.so`])], { encoding: "utf8" });
      expect(f.status).toBe(0);
      expect(readFileSync(join(dir, "one.so"), "utf8")).toBe("B");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("a failed live build names its step, or says the host gave no output", () => {
    expect(describeLiveBuildFailure(2, "compiled arkfix\nLIVE_STEP_FAILED hash-libraries exit 2: cd target/release\n", "")).toContain("step 'hash-libraries' (exit 2): cd target/release");
    expect(describeLiveBuildFailure(255, "", "Connection reset")).toContain("no output from the host");
    expect(describeLiveBuildFailure(255, "", "Connection reset")).toContain("ssh stderr: Connection reset");
  });
});
