import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import {
  DOOR_SLOTS,
  LINUX_WARM_WORKSPACES,
  PROOF_LINE,
  type Proof,
  checkCommands,
  compileInputs,
  cratesFromArgs,
  formatCargoErrors,
  httpsUrl,
  loadSpec,
  parseProofLine,
  pathDeps,
  readProof,
  remoteScript,
  warmSlotsScript,
  writeProof,
} from "./windows-client.ts";

const root = path.resolve(import.meta.dir, "../..");
const spec = loadSpec();

describe("the door compiles every Windows client crate a change reaches", () => {
  type Entry = { name: string; crates?: unknown; skipCrates?: string[]; run: string };
  const door = JSON.parse(readFileSync(path.join(root, "door.json"), "utf8")) as { lint?: Entry[]; tests?: Entry[] };

  test("door.json runs the Windows client compile for every crate the change reaches, beside the tests (not before them)", () => {
    // In the tests stage it runs in parallel with the bun suites; in lint it ran before them and a client change went
    // over the door's 60 s (27 s compile + 31 s tests, Dec 21).
    const e = (door.tests ?? []).find((x) => x.run.includes("tools/gate/windows-client.ts"));
    expect(e).toBeDefined();
    // `true`, not "owners": a change to a path dependency (ark-ui, helpers/) must reach ark-render's compile too.
    expect(e!.crates).toBe(true);
    expect(e!.run).toContain("run {crates}");
    // Its own target dir per slot: one shared across checkouts reuses another slot's artifacts (cargo's mtime check).
    expect((e as { env?: Record<string, string> }).env?.CARGO_TARGET_DIR).toBe("{cache}/target-win");
    for (const c of spec.crates) expect(e!.skipCrates ?? []).not.toContain(c.name);
  });

  test("every crate a Cargo.toml marks Windows-only is in the gate, and only those", () => {
    const marked = new Set<string>();
    for (const f of new Bun.Glob("**/Cargo.toml").scanSync({ cwd: root })) {
      if (/(^|\/)(node_modules|target)\//.test(f.replace(/\\/g, "/"))) continue;
      const toml = readFileSync(path.join(root, f), "utf8");
      if (!/test-os\s*=\s*\[\s*"windows"\s*\]/.test(toml)) continue;
      const m = Bun.TOML.parse(toml) as { package?: { name?: string } };
      if (m.package?.name) marked.add(m.package.name);
    }
    expect([...marked].sort()).toEqual(spec.crates.map((c) => c.name).sort());
  });

  test("after landing, the runner compiles the landed tree too (a push around the door opens an issue)", () => {
    const after = (JSON.parse(readFileSync(path.join(root, "door.json"), "utf8")) as { after?: { run: string }[] }).after ?? [];
    expect(after.some((x) => x.run === "bun tools/gate/windows-client.ts run")).toBe(true);
  });

  test("the Linux check skips only crates this gate checks", () => {
    const skipped = new Set((door.lint ?? []).flatMap((x) => x.skipCrates ?? []));
    for (const name of skipped) expect(spec.crates.map((c) => c.name)).toContain(name);
  });
});

describe("client tree key inputs", () => {
  test("pathDeps reads every dependency table, target-specific ones too", () => {
    const toml = `
[dependencies]
a = { path = "../a" }
serde = "1"
[dev-dependencies]
b = { path = "../../helpers/b" }
[build-dependencies]
c = { path = "c" }
[target.'cfg(windows)'.dependencies]
d = { path = "../d" }
`;
    expect(pathDeps("ark-render/crates/x", toml).sort()).toEqual(["ark-render/crates/a", "ark-render/crates/d", "ark-render/crates/x/c", "ark-render/helpers/b"].sort());
  });

  test("compileInputs follows path dependencies transitively and adds each workspace's manifest and lockfile", () => {
    const files: Record<string, string> = {
      "w/crates/app/Cargo.toml": `[dependencies]\nlib = { path = "../lib" }`,
      "w/crates/lib/Cargo.toml": `[dependencies]\nshared = { path = "../../../shared" }`,
      "shared/Cargo.toml": `[package]\nname = "shared"`,
    };
    const got = compileInputs({ target: "t", pdbSha256: "x", crates: [{ name: "app", dir: "w/crates/app", workspace: "w" }] }, (f) => files[f] ?? null);
    for (const want of ["w/crates/app", "w/crates/lib", "shared", "w/Cargo.toml", "w/Cargo.lock", "rust-toolchain.toml", "tools/gate/windows-client.json"]) expect(got).toContain(want);
  });

  test("today's client inputs include the payload, its loader, ark-ui and the helpers they use", () => {
    const read = (f: string) => {
      try {
        return readFileSync(path.join(root, f), "utf8");
      } catch {
        return null;
      }
    };
    const got = compileInputs(spec, read);
    for (const want of ["ark-render/crates/ark-render", "ark-render/crates/ark-loader", "ark-render/crates/ark-ui", "helpers/ark-contracts", "games/evolved/arkpdb", "installer"]) expect(got).toContain(want);
    // Server-only crates are not client inputs: a server landing keeps the client proof.
    for (const not of ["ark-render/crates/arkfix", "ark-render/crates/livemods"]) expect(got).not.toContain(not);
  });
});

describe("run and proofs", () => {
  test("door's {crates} args parse to crate names", () => {
    expect(cratesFromArgs(["-p", "ark-ui", "-p", "ark-render"])).toEqual(["ark-ui", "ark-render"]);
    expect(cratesFromArgs(["-parkfix"])).toEqual(["arkfix"]);
    expect(cratesFromArgs([])).toEqual([]);
  });

  test("one cargo check per workspace, each with its own target dir, filtered to door's -p crates so parallel entries never contend on the same target lock", () => {
    const cmds = checkCommands(spec, "/c/t");
    expect(cmds.map((c) => c.ws)).toEqual(["ark-render", "installer"]);
    expect(new Set(cmds.map((c) => c.targetDir)).size).toBe(2);
    for (const c of cmds) {
      expect(c.argv.slice(0, 2)).toEqual(["cargo", "check"]);
      expect(c.argv).toContain("x86_64-pc-windows-msvc");
      expect(c.argv).toContain("--all-targets");
    }
    expect(cmds[0]!.argv.join(" ")).toContain("-p ark-render -p ark-loader");
    // Filtering by `-p` keeps only the workspace(s) that match, avoiding 2x parallel compiles on the same target dir.
    const onlyRender = checkCommands(spec, "/c/t", ["ark-render"]);
    expect(onlyRender.map((c) => c.ws)).toEqual(["ark-render"]);
    const onlyInstaller = checkCommands(spec, "/c/t", ["ark-patcher"]);
    expect(onlyInstaller.map((c) => c.ws)).toEqual(["installer"]);
    expect(onlyInstaller[0]!.targetDir).toBe("/c/t-installer");
  });

  test("formatCargoErrors strips progress chatter and preserves all error headlines on long output", () => {
    const noisy = [
      "   Compiling foo v0.1.0",
      "    Checking ark-render v0.1.0",
      ...Array.from({ length: 50 }, (_, i) => [
        `error[E0425]: cannot find value \`x${i}\``,
        ` --> src/f${i}.rs:${i + 1}:5`,
        `  |`,
        `${i + 1} | let y = x${i};`,
      ]).flat(),
    ].join("\n");
    const out = formatCargoErrors(noisy, 60);
    expect(out).not.toContain("Compiling foo");
    expect(out).toContain("error[E0425]: cannot find value `x0`");
    expect(out).toContain("--> src/f0.rs:1:5");
    expect(out.split("\n").length).toBeLessThanOrEqual(60);
  });

  test("the proof line round-trips and the proof store keys by tree", () => {
    const p: Proof = { key: "k1", sha: "a".repeat(40), ok: true, at: "2026-12-21T00:00:00Z", host: "h", ms: 5, target: "t", crates: ["ark-render"] };
    expect(parseProofLine(`noise\n${PROOF_LINE}${JSON.stringify(p)}\n`)).toEqual(p);
    expect(parseProofLine("windows client compile FAILED")).toBeNull();
    const dir = mkdtempSync(path.join(tmpdir(), "wcc-"));
    expect(readProof("k1", dir)).toBeNull();
    writeProof(p, dir);
    expect(readProof("k1", dir)).toEqual(p);
    expect(readProof("k2", dir)).toBeNull();
  });

  test("the runner script compiles only a full sha, from an https clone", () => {
    expect(() => remoteScript("https://github.com/o/r.git", "abc123")).toThrow();
    const s = remoteScript("https://github.com/o/r.git", "b".repeat(40));
    expect(s).toContain("--detach 'bbbb");
    // It runs the gate it ships, not the tree's copy (trunk before the gate, or an older tree, has none).
    expect(s).toContain('exec bun "$g/windows-client.ts" run');
    expect(s).toContain('base64 -d > "$g/windows-client.json"');
    expect(httpsUrl("git@github.com:o/r.git")).toBe("https://github.com/o/r.git");
  });
});

/** Git Bash on Windows (never System32's WSL bash), bash elsewhere. */
function bashExe(): string {
  if (process.platform === "win32") for (const p of ["C:/Program Files/Git/bin/bash.exe", "C:/Program Files/Git/usr/bin/bash.exe"]) if (existsSync(p)) return p;
  return Bun.which("bash") ?? "bash";
}

describe("provision warms every door slot at origin/main, under door's slot locks", () => {
  test("a stale slot moves to main, missing slots are made, a held slot is skipped, a dead lock is taken, main is fetched from the URL", () => {
    // Dec 21: slot 2 held a pre-rewrite commit; warming "whatever it held" failed in 1 s, the slot stayed cold and the
    // next door to take it paid a 40 s cold compile (62.4 s door). Slots 3 and 4 were never warmed at all.
    const home = mkdtempSync(path.join(tmpdir(), "wcc-warm-")).replace(/\\/g, "/");
    const stub = `${home}/bin`;
    const setup = [
      "set -e",
      `mkdir -p "${stub}" && printf '#!/bin/sh\\necho "$(basename "$PWD") $CARGO_TARGET_DIR W=$RUSTC_WRAPPER $@" >> "$HOME/cargo.log"\\n' > "${stub}/cargo" && printf '#!/bin/sh\\nexit 0\\n' > "${stub}/sccache" && chmod +x "${stub}/cargo" "${stub}/sccache"`,
      'c="$HOME/door/OpenARK"; mkdir -p "$c/ark-render" && cd "$c" && git init -q -b main && git config user.email t@t && git config user.name t',
      `for d in ${LINUX_WARM_WORKSPACES.map((w) => w.ws).filter(Boolean).join(" ")}; do mkdir -p "$c/$d" && echo x > "$c/$d/.warmkeep"; done`,
      'echo a > ark-render/Cargo.toml && git add -A && git commit -qm A && git rev-parse HEAD > "$HOME/A"',
      'echo b > ark-render/Cargo.toml && git commit -qam B && git rev-parse HEAD > "$HOME/B"',
      // Door's clone: no origin remote and no B yet (door seed fetched an older trunk); the warm fetches B from the URL.
      'mkdir -p "$HOME/src" && mv "$c/.git" "$HOME/src/.git" && git -C "$HOME/src" checkout -q -f main',
      'git init -q "$c" && git -C "$c" fetch -q "$HOME/src" "$(cat "$HOME/A")" && git -C "$c" update-ref refs/door/trunk FETCH_HEAD && rm -rf "$c/ark-render"',
      'git worktree add -q --detach "$HOME/door/OpenARK.slots/2" "$(cat "$HOME/A")" && touch "$HOME/door/OpenARK.slots/2/junk"',
      'mkdir -p "$HOME/door/OpenARK.slots/after.lock" && echo 999999 > "$HOME/door/OpenARK.slots/after.lock/pid"',
    ].join("\n");
    const env = { ...process.env, HOME: home, GIT_CONFIG_NOSYSTEM: "1" };
    const run = (script: string) => spawnSync(bashExe(), ["-c", script], { env, encoding: "utf8" });
    const s0 = run(setup);
    expect(s0.status, s0.stderr).toBe(0);
    const B = readFileSync(`${home}/B`, "utf8").trim();
    // A plain path stands in for the https URL (the script only fetches it); the URL check is tested below.
    writeFileSync(`${home}/warm.sh`, warmSlotsScript(spec, B, "https://github.com/o/r.git").replace("https://github.com/o/r.git", `${home}/src`));
    // Slot 3 is held by a live process, the way a running door holds it.
    const r = run(
      `export PATH="${stub}:$PATH"; mkdir "$HOME/door/OpenARK.slots/3.lock"; sleep 60 & echo $! > "$HOME/door/OpenARK.slots/3.lock/pid"; bash "$HOME/warm.sh"; s=$?; kill $!; exit $s`,
    );
    expect(r.status, r.stderr).toBe(0);
    const lines = r.stdout.trim().split("\n");
    expect(lines.find((l) => l.startsWith("warm 3:"))).toContain("held by a door");
    for (const n of ["1", "2", "4", "after"]) expect(lines.find((l) => l.startsWith(`warm ${n}:`)) ?? "").toMatch(/^warm \S+: \d+ s$/);
    const log = readFileSync(`${home}/cargo.log`, "utf8").trim().split("\n");
    const ws = new Set(checkCommands(spec, "x").map((c) => c.ws)).size;
    for (const n of ["1", "2", "4", "after"]) {
      // Every slot sits at B (the held slot 3 does not: it was never checked out).
      const head = spawnSync("git", ["-C", `${home}/door/OpenARK.slots/${n}`, "rev-parse", "HEAD"], { encoding: "utf8" }).stdout.trim();
      expect(head).toBe(B);
      const mine = log.filter((l) => l.includes(`door/.cache/OpenARK/${n}/`));
      // The Windows client check, into the slot's {cache}/target-win, once per client workspace.
      const win = mine.filter((l) => l.includes("--target"));
      expect(win.length).toBe(ws);
      expect(win[0]).toMatch(new RegExp(`door/\\.cache/OpenARK/${n}/target-win`));
      // The Linux door stages' compiles, into the slot's {shared}/target<ws>, once per warm workspace:
      // {shared} is per slot, so a slot warmed only for Windows still paid a cold Linux build (Dec 21: 13 cold
      // checks at 28-45 s ate the 60 s budget; warm they are 0.3-1.1 s, sccache on).
      const checks = mine.filter((l) => /\bcheck --all-targets\b/.test(l) && !l.includes("--target"));
      const tests = mine.filter((l) => l.includes("test --profile fast --lib --no-run"));
      expect(checks.length).toBe(LINUX_WARM_WORKSPACES.length);
      expect(tests.length).toBe(LINUX_WARM_WORKSPACES.length);
      for (const l of [...checks, ...tests]) expect(l).toContain(`door/.cache/OpenARK/${n}/shared/target`);
      expect(checks.some((l) => l.includes("shared/target W="))).toBe(true);
      expect(checks.some((l) => l.includes("shared/target-games-evolved-ark-server"))).toBe(true);
      // The Windows-only crates the Linux stages skip stay skipped in the warm (ark-panel from the tests only),
      // and the excludes ride with --workspace: cargo refuses --exclude without it, which failed ark-render's
      // warm on every slot on Dec 21 while looking like a compile error.
      expect(checks.some((l) => l.includes("--all-targets --workspace --exclude ark-render --exclude ark-loader"))).toBe(true);
      expect(tests.some((l) => l.includes("--no-run --workspace --exclude ark-render --exclude ark-loader --exclude ark-panel"))).toBe(true);
      expect(checks.some((l) => l.includes("--exclude ark-panel"))).toBe(false);
      // sccache is detected, not assumed: a runner without it (Boat) warms unwrapped instead of failing every
      // Linux compile. With one on PATH the warm uses it (the stub above).
      expect(checks.some((l) => /W=\S*sccache/.test(l))).toBe(true);
      expect(tests.some((l) => /W=\S*sccache/.test(l))).toBe(true);
    }
    const script = readFileSync(`${home}/warm.sh`, "utf8");
    expect(script).toContain("SCC=$(command -v sccache || true)");
    expect(script).toContain('RUSTC_WRAPPER="$SCC"');
    expect(script).not.toContain("RUSTC_WRAPPER=sccache ");
    expect(log.some((l) => l.startsWith("3 "))).toBe(false);
    expect(existsSync(`${home}/door/OpenARK.slots/2/junk`)).toBe(false);
    for (const n of DOOR_SLOTS.filter((x) => x !== "3")) expect(existsSync(`${home}/door/OpenARK.slots/${n}.lock`)).toBe(false);
    expect(() => warmSlotsScript(spec, "main", "https://github.com/o/r.git")).toThrow();
    expect(() => warmSlotsScript(spec, B, "git@github.com:o/r.git")).toThrow();
  });
});
