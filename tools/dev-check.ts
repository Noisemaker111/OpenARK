#!/usr/bin/env bun
// dev-check.ts — `openark dev-check`: ONE fast, multi-platform check after any ARK edit.
//
// Detects every file touched in the working tree + branch (vs origin/main) and runs ALL affected
// platform checks IN PARALLEL in one shot — never leaving Windows-only or Linux-only errors for `door`:
//   - api          : game-API static pass (UPROPERTY reflect, client symbols, GAME_FIELDS, arkmods verbs)
//   - hygiene      : FString, raw offset arithmetic, drift, rails, doc-drift
//   - win-client   : `cargo check --target x86_64-pc-windows-msvc --all-targets` on compute (off Jon's PC)
//   - linux-server : `cargo check --all-targets` + `cargo test --profile fast --lib` on compute (catches live.rs/arkfix!)
//   - ts           : `tsc --noEmit` + affected `*.test.ts` (root, ark-render, panel/web)
//
// When both `win-client` and `linux-server` are needed, they execute concurrently inside ONE single
// `compute` invocation so there is only one sync round-trip. Every error from every platform is
// printed together in concise form (no cargo progress chatter, no fixing one error per 60 s door run).
//
// Usage:
//   openark dev-check [file|crate...] [--filter <test>] [--working-only] [--all] [--dry-run] [--json]
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatCargoErrors, loadSpec } from "./gate/windows-client.ts";
import { apiCheck, ensurePregenBindings } from "./mod-api.ts";
import { runModPerf } from "./mod-perf.ts";
import { checkHygiene } from "./openark-hygiene.ts";
import { commandError, flagValue, wantsJson } from "./openark-shared.ts";

const root = path.resolve(fileURLToPath(new URL("../", import.meta.url)));

export interface RemoteTask {
  id: "win-client" | "linux-server";
  label: string;
  crates: string[];
  workspace: string;
  shell: string;
  needsPdb: boolean;
}

export interface DevCheckPlan {
  files: string[];
  runApi: boolean;
  runHygiene: boolean;
  runPerf: boolean;
  winCrates: { workspace: string; crates: string[] }[];
  linuxChecks: { workspace: string; checkCrates: string[]; testCrates: string[] }[];
  tsRoots: ("root" | "ark-render" | "panel-web")[];
  bunTests: string[];
  remoteTasks: RemoteTask[];
}

const WIN_ONLY_CRATES = new Set(["ark-render", "ark-loader", "ark-patcher"]);

function norm(p: string): string {
  return p.replace(/\\/g, "/").replace(/^\.\//, "");
}

/**
 * Pure planner: maps changed repo-relative file paths into the minimal set of cross-platform checks
 * that catches every compile, type, API, hygiene, and unit-test failure before `door`.
 */
export function planDevChecks(
  rawFiles: string[],
  opts: { filter?: string; pdbSha?: string; rustc?: string; all?: boolean } = {},
): DevCheckPlan {
  const files = [...new Set(rawFiles.map(norm).filter(Boolean))].sort();
  const pdbSha = opts.pdbSha ?? loadSpec().pdbSha256;
  const filterArg = opts.filter ? ` -- ${opts.filter.replace(/[^A-Za-z0-9_:-]/g, "")}` : "";

  let runApi = Boolean(opts.all);
  let runHygiene = Boolean(opts.all);
  let runPerf = Boolean(opts.all);

  const winArkRender = new Set<string>();
  const winInstaller = new Set<string>();
  const linuxArkCheck = new Set<string>();
  const linuxArkTest = new Set<string>();
  const linuxGames = new Map<string, string>(); // workspace -> crate
  const tsRoots = new Set<"root" | "ark-render" | "panel-web">();
  const bunTests = new Set<string>();

  if (opts.all) {
    winArkRender.add("ark-render");
    winArkRender.add("ark-loader");
    winInstaller.add("ark-patcher");
    linuxArkCheck.add("livemods");
    linuxArkCheck.add("arkfix");
    linuxArkCheck.add("ark-ui");
    linuxArkTest.add("livemods");
    linuxArkTest.add("arkfix");
    linuxArkTest.add("ark-ui");
    tsRoots.add("root");
  }

  for (const f of files) {
    if (/\.(rs|md|blood)$|settings\.json$/.test(f) || f.startsWith("tools/")) runHygiene = true;

    // Static game-API pass covers mod/payload/server crates
    if (/^ark-render\/crates\/(ark-render|ark-loader|ark-ui|livemods|arkfix)\//.test(f)) {
      runApi = true;
    }
    if (/^ark-render\/crates\/(ark-render|livemods)\/src\//.test(f)) {
      runPerf = true;
    }

    // ark-render workspace crates
    const arkCrate = /^ark-render\/crates\/([^/]+)\//.exec(f)?.[1];
    if (arkCrate) {
      if (arkCrate === "ark-render") {
        winArkRender.add("ark-render");
      } else if (arkCrate === "ark-loader" || arkCrate === "ark-loader-abi") {
        winArkRender.add("ark-loader");
        winArkRender.add("ark-render");
      } else if (arkCrate === "ark-ui" || arkCrate === "ui-raster") {
        winArkRender.add("ark-render"); // ark-render depends on ark-ui
        linuxArkCheck.add("ark-ui");
        linuxArkTest.add("ark-ui");
        if (arkCrate === "ui-raster") {
          linuxArkCheck.add("ui-raster");
          linuxArkTest.add("ui-raster");
        }
      } else if (arkCrate === "livemods") {
        linuxArkCheck.add("livemods");
        linuxArkTest.add("livemods");
      } else if (arkCrate === "arkfix") {
        linuxArkCheck.add("arkfix");
        linuxArkTest.add("arkfix");
      } else if (arkCrate === "panel") {
        if (f.startsWith("ark-render/crates/panel/web/")) {
          tsRoots.add("panel-web");
        } else {
          linuxArkCheck.add("ark-panel");
          linuxArkTest.add("ark-panel");
        }
      } else if (arkCrate === "arkswarm") {
        linuxArkCheck.add("arkswarm");
        linuxArkTest.add("arkswarm");
      } else if (arkCrate === "arkhook" || arkCrate === "ark-net-fast" || arkCrate === "ark-stream" || arkCrate === "ark-texwire" || arkCrate === "dxbc") {
        winArkRender.add("ark-render");
        linuxArkCheck.add(arkCrate);
        linuxArkTest.add(arkCrate);
      } else {
        linuxArkCheck.add(arkCrate);
        linuxArkTest.add(arkCrate);
      }
    }

    // Shared helpers / protocol / contracts reach Windows client and Linux crates
    if (f.startsWith("helpers/ark-contracts/")) {
      winArkRender.add("ark-render");
      winArkRender.add("ark-loader");
      winInstaller.add("ark-patcher");
      linuxArkCheck.add("ark-panel");
    } else if (f.startsWith("helpers/steam-content/")) {
      winInstaller.add("ark-patcher");
    } else if (f.startsWith("installer/")) {
      winInstaller.add("ark-patcher");
    } else if (f.startsWith("games/evolved/")) {
      const crate = /^games\/evolved\/([^/]+)\//.exec(f)?.[1];
      if (crate) {
        linuxGames.set(`games/evolved/${crate}`, crate);
        if (crate === "arkpdb") winArkRender.add("ark-render");
        if (crate === "ark-server-abi") {
          linuxArkCheck.add("livemods");
          linuxArkCheck.add("arkfix");
        }
      }
    }

    // TypeScript / Bun tests
    if (/\.(ts|tsx)$/.test(f)) {
      if (f.startsWith("ark-render/crates/panel/web/")) {
        tsRoots.add("panel-web");
      } else if (f.startsWith("ark-render/")) {
        tsRoots.add("ark-render");
      } else {
        tsRoots.add("root");
      }
      if (f.endsWith(".test.ts") && !f.endsWith(".perf.test.ts")) {
        bunTests.add(f);
      } else if (!f.startsWith("ark-render/crates/panel/web/")) {
        const sibling = f.replace(/\.tsx?$/, ".test.ts");
        if (existsSync(path.join(root, sibling))) bunTests.add(sibling);
      }
    }
  }

  const winCrates: { workspace: string; crates: string[] }[] = [];
  if (winArkRender.size) winCrates.push({ workspace: "ark-render", crates: [...winArkRender].sort() });
  if (winInstaller.size) winCrates.push({ workspace: "installer", crates: [...winInstaller].sort() });

  const linuxChecks: { workspace: string; checkCrates: string[]; testCrates: string[] }[] = [];
  if (linuxArkCheck.size || linuxArkTest.size) {
    linuxChecks.push({
      workspace: "ark-render",
      checkCrates: [...linuxArkCheck].filter((c) => !WIN_ONLY_CRATES.has(c)).sort(),
      testCrates: [...linuxArkTest].filter((c) => !WIN_ONLY_CRATES.has(c)).sort(),
    });
  }
  for (const [ws, crate] of [...linuxGames.entries()].sort()) {
    linuxChecks.push({ workspace: ws, checkCrates: [crate], testCrates: [crate] });
  }

  const remoteTasks: RemoteTask[] = [];
  if (winCrates.length) {
    const parts = winCrates.map((w) => {
      const pFlags = w.crates.map((c) => `-p ${c}`).join(" ");
      const needsPdb = w.crates.includes("ark-render");
      const envPrefix = needsPdb ? `ARK_PREGEN_BINDINGS_DIR="$TMPD/bindings" ARK_PDB_SHA256=${pdbSha} ` : "";
      const targetDir = w.workspace === "ark-render" ? `"$HOME/.cache/OpenARK/devcheck-win"` : `"$HOME/.cache/OpenARK/devcheck-win-${w.workspace}"`;
      return `${envPrefix}CARGO_BUILD_TARGET=x86_64-pc-windows-msvc CARGO_TARGET_DIR=${targetDir} cargo check --manifest-path ${w.workspace}/Cargo.toml ${pFlags} --all-targets --color never`;
    });
    const ensureTarget = `(rustup target list --installed | grep -qx x86_64-pc-windows-msvc || rustup target add x86_64-pc-windows-msvc >/dev/null 2>&1)`;
    remoteTasks.push({
      id: "win-client",
      label: `win-client (${winCrates.flatMap((w) => w.crates).join(", ")})`,
      crates: winCrates.flatMap((w) => w.crates),
      workspace: winCrates.map((w) => w.workspace).join(","),
      shell: `${ensureTarget} && ${parts.join(" && ")}`,
      needsPdb: winCrates.some((w) => w.crates.includes("ark-render")),
    });
  }
  if (linuxChecks.length) {
    const parts = linuxChecks.map((l) => {
      const targetSuffix = l.workspace.replace(/\//g, "-");
      const targetDir = `"$HOME/.cache/OpenARK/devcheck-linux-${targetSuffix}"`;
      const checkFlags = l.checkCrates.map((c) => `-p ${c}`).join(" ");
      const testFlags = l.testCrates.map((c) => `-p ${c}`).join(" ");
      const steps: string[] = [];
      if (l.checkCrates.length) {
        steps.push(`CARGO_TARGET_DIR=${targetDir} cargo check --manifest-path ${l.workspace}/Cargo.toml ${checkFlags} --all-targets --color never`);
      }
      if (l.testCrates.length) {
        steps.push(`CARGO_TARGET_DIR=${targetDir} cargo test --manifest-path ${l.workspace}/Cargo.toml ${testFlags} --profile fast --lib --color never${filterArg}`);
      }
      return steps.join(" && ");
    });
    remoteTasks.push({
      id: "linux-server",
      label: `linux-server (${linuxChecks.flatMap((l) => l.checkCrates).join(", ")})`,
      crates: linuxChecks.flatMap((l) => l.checkCrates),
      workspace: linuxChecks.map((l) => l.workspace).join(","),
      shell: parts.join(" && "),
      needsPdb: false,
    });
  }

  return {
    files,
    runApi,
    runHygiene,
    runPerf,
    winCrates,
    linuxChecks,
    tsRoots: [...tsRoots].sort(),
    bunTests: [...bunTests].sort(),
    remoteTasks,
  };
}

/** Builds a single bash script that runs all remote platform tasks in parallel with clean markers. */
export function buildBatchedRemoteScript(tasks: RemoteTask[], pregen?: { rhiB64: string; gameB64: string } | null): string {
  if (tasks.length === 0) return "";
  const lines = [
    "set -u",
    'SCC=$(command -v sccache || true); if [ -n "$SCC" ]; then export RUSTC_WRAPPER="$SCC"; else unset RUSTC_WRAPPER; fi',
    'TMPD=$(mktemp -d); trap "rm -rf \\"$TMPD\\"" EXIT',
  ];
  if (pregen) {
    lines.push('mkdir -p "$TMPD/bindings"');
    lines.push(`printf '%s' '${pregen.rhiB64}' | base64 -d | gunzip > "$TMPD/bindings/rhi.rs"`);
    lines.push(`printf '%s' '${pregen.gameB64}' | base64 -d | gunzip > "$TMPD/bindings/game.rs"`);
  }
  for (const t of tasks) {
    lines.push(`( ${t.shell} ) >"$TMPD/${t.id}.out" 2>&1 & PID_${t.id.replace(/-/g, "_")}=$!`);
  }
  lines.push("OVERALL=0");
  for (const t of tasks) {
    const pidVar = `PID_${t.id.replace(/-/g, "_")}`;
    lines.push(`wait "$${pidVar}"; EC=$?`);
    lines.push(`echo "<<<DEVCHECK:START:${t.id}:$EC>>>"`);
    lines.push(`cat "$TMPD/${t.id}.out"`);
    lines.push(`echo "<<<DEVCHECK:END:${t.id}>>>"`);
    lines.push(`[ "$EC" -ne 0 ] && OVERALL=1`);
  }
  lines.push("exit $OVERALL");
  return lines.join("\n");
}

export interface ParsedRemoteSection {
  id: string;
  exitCode: number;
  output: string;
}

export function parseBatchedRemoteOutput(raw: string): ParsedRemoteSection[] {
  const out: ParsedRemoteSection[] = [];
  const re = /<<<DEVCHECK:START:([a-z-]+):(\d+)>>>\r?\n([\s\S]*?)<<<DEVCHECK:END:\1>>>/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(raw)) !== null) {
    out.push({ id: m[1]!, exitCode: Number(m[2]!), output: m[3] ?? "" });
  }
  return out;
}

function gitLines(args: string[], preserveLeading = false): string[] {
  const r = spawnSync("git", args, { cwd: root, encoding: "utf8", maxBuffer: 32 << 20 });
  if (r.status !== 0) return [];
  return (r.stdout ?? "")
    .split(/\r?\n/)
    .map((l) => (preserveLeading ? l.trimEnd() : l.trim()))
    .filter((l) => l.trim().length > 0);
}

/** Parses `git status --porcelain` lines without stripping the leading index status space (`" M path"`). */
export function parsePorcelainStatus(text: string): string[] {
  const out: string[] = [];
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trimEnd();
    if (line.length < 4) continue;
    const f = line.slice(3).replace(/^.* -> /, "").replace(/^"|"$/g, "");
    if (f) out.push(norm(f));
  }
  return out;
}

export function detectChangedFiles(workingOnly = false): string[] {
  const out = new Set<string>();
  const r = spawnSync("git", ["status", "--porcelain", "-uall"], { cwd: root, encoding: "utf8", maxBuffer: 32 << 20 });
  if (r.status === 0) {
    for (const f of parsePorcelainStatus(r.stdout ?? "")) out.add(f);
  }
  if (!workingOnly) {
    for (const f of gitLines(["diff", "--name-only", "origin/main...HEAD"])) {
      out.add(norm(f));
    }
  }
  return [...out].sort();
}

function resolvePdbInputJson(pdbSha: string): string | null {
  const candidates = [
    path.join(process.env.ARK_DIR ?? "", "ShooterGame", "Binaries", "Win64", "ShooterGame.pdb"),
    path.join(process.env.USERPROFILE ?? process.env.HOME ?? "", ".openark", "ase-dev", "ARK", "ShooterGame", "Binaries", "Win64", "ShooterGame.pdb"),
    "C:/Program Files (x86)/Steam/steamapps/common/ARK/ShooterGame/Binaries/Win64/ShooterGame.pdb",
  ];
  const pdb = candidates.find((p) => p && existsSync(p));
  if (!pdb) return null;
  const cachePath = path.join(root, "target", "pdb-sha256.json");
  let sha = pdbSha;
  try {
    const st = statSync(pdb);
    if (existsSync(cachePath)) {
      const c = JSON.parse(readFileSync(cachePath, "utf8")) as { path: string; size: number; mtimeMs: number; sha256: string };
      if (c.path === pdb && c.size === st.size && c.mtimeMs === st.mtimeMs) sha = c.sha256;
    } else {
      sha = createHash("sha256").update(readFileSync(pdb)).digest("hex");
      mkdirSync(path.dirname(cachePath), { recursive: true });
      writeFileSync(cachePath, JSON.stringify({ path: pdb, size: st.size, mtimeMs: st.mtimeMs, sha256: sha }));
    }
  } catch {}
  const inputsPath = path.join(root, "target", "compute-inputs", "shootergame-pdb.json");
  mkdirSync(path.dirname(inputsPath), { recursive: true });
  writeFileSync(inputsPath, JSON.stringify([{ path: pdb, sha256: sha }]));
  return inputsPath;
}

export interface StepResult {
  name: string;
  ok: boolean;
  ms: number;
  summary: string;
  details?: string;
}

async function runSpawn(argv: string[], cwd: string): Promise<{ code: number; out: string; ms: number }> {
  const t0 = performance.now();
  const p = Bun.spawn(argv, { cwd, stdout: "pipe", stderr: "pipe" });
  const [o, e] = await Promise.all([new Response(p.stdout).text(), new Response(p.stderr).text()]);
  return { code: await p.exited, out: `${o}${e}`, ms: Math.round(performance.now() - t0) };
}

export async function runDevCheck(plan: DevCheckPlan): Promise<{ ok: boolean; totalMs: number; steps: StepResult[] }> {
  const t0 = performance.now();
  const promises: Promise<StepResult[]>[] = [];

  if (plan.runApi) {
    promises.push(
      apiCheck(root).then((r) => {
        const errs = r.findings.filter((f) => f.level === "error");
        const warns = r.findings.filter((f) => f.level === "warn");
        const details = errs.length
          ? errs.map((f) => `  ${f.check.padEnd(8)} ${f.at}  ${f.msg}`).join("\n")
          : undefined;
        return [{
          name: "api",
          ok: r.ok,
          ms: r.ms,
          summary: `${errs.length} err, ${warns.length} warn`,
          details,
        }];
      }),
    );
  }

  if (plan.runPerf) {
    promises.push(
      Promise.resolve().then(() => {
        const perfFiles = plan.files.filter((f) => /^ark-render\/crates\/(ark-render|livemods)\/src\//.test(f));
        const r = runModPerf({ mode: perfFiles.length ? "changed" : "report", changedFiles: perfFiles });
        const failedRows = r.features.filter((f) => r.failed.includes(`${f.side}:${f.feature}`));
        const details = failedRows.length
          ? failedRows.flatMap((row) =>
              row.findings
                .filter((x) => x.severity === "fail")
                .map((x) => `  ${row.side}:${row.feature} [${x.axis}/${x.code}] ${x.msg}`),
            ).join("\n")
          : undefined;
        return [{
          name: "perf",
          ok: r.ok,
          ms: r.ms,
          summary: r.ok
            ? perfFiles.length ? `${perfFiles.length} file(s) within budget` : `${r.features.length} features ranked`
            : `${r.failed.join(", ")} over budget`,
          details,
        }];
      }),
    );
  }

  if (plan.runHygiene) {
    promises.push(
      (async () => {
        const s0 = performance.now();
        const h = await checkHygiene(root);
        const ms = Math.round(performance.now() - s0);
        const bad = h.checks.filter((c) => !c.ok);
        return [{
          name: "hygiene",
          ok: h.ok,
          ms,
          summary: h.ok ? `${h.checks.length} checks ok` : `${bad.length} failed`,
          details: bad.length ? bad.map((c) => `  ${c.id}: ${c.detail}`).join("\n") : undefined,
        }];
      })(),
    );
  }

  for (const tsRoot of plan.tsRoots) {
    const cwd = tsRoot === "root" ? root : tsRoot === "ark-render" ? path.join(root, "ark-render") : path.join(root, "ark-render/crates/panel/web");
    const bunx = Bun.which("bunx") ?? "bunx";
    promises.push(
      runSpawn([bunx, "tsc", "--noEmit", "-p", "."], cwd).then((r) => {
        const errs = r.out.trim().split(/\r?\n/).filter((l) => /error TS\d+:/.test(l));
        return [{
          name: `tsc (${tsRoot})`,
          ok: r.code === 0,
          ms: r.ms,
          summary: r.code === 0 ? "0 errors" : `${errs.length || 1} error(s)`,
          details: r.code === 0 ? undefined : (errs.length ? errs.slice(0, 40) : r.out.trim().split(/\r?\n/).slice(-25)).map((l) => `  ${l}`).join("\n"),
        }];
      }),
    );
  }

  if (plan.bunTests.length) {
    promises.push(
      runSpawn([process.execPath, "test", "--timeout", "30000", ...plan.bunTests], root).then((r) => {
        const pass = /(\d+) pass/.exec(r.out)?.[1] ?? "0";
        const fail = /(\d+) fail/.exec(r.out)?.[1] ?? "0";
        const errLines = r.out.split(/\r?\n/).filter((l) => /\(fail\)|error:|expect\(/.test(l)).slice(0, 30);
        return [{
          name: "bun-test",
          ok: r.code === 0,
          ms: r.ms,
          summary: `${pass} pass, ${fail} fail (${plan.bunTests.length} file${plan.bunTests.length === 1 ? "" : "s"})`,
          details: r.code === 0 ? undefined : errLines.map((l) => `  ${l}`).join("\n"),
        }];
      }),
    );
  }

  if (plan.remoteTasks.length) {
    promises.push(
      (async () => {
        const s0 = performance.now();
        const compute = Bun.which("compute");
        if (!compute) {
          return [{ name: "remote-rust", ok: false, ms: 0, summary: "`compute` CLI not found on PATH" }];
        }
        let pregen: { rhiB64: string; gameB64: string } | null = null;
        if (plan.remoteTasks.some((t) => t.needsPdb)) {
          const cached = await ensurePregenBindings(root);
          if (cached) {
            pregen = {
              rhiB64: Buffer.from(Bun.gzipSync(readFileSync(path.join(cached.dir, "rhi.rs")))).toString("base64"),
              gameB64: Buffer.from(Bun.gzipSync(readFileSync(path.join(cached.dir, "game.rs")))).toString("base64"),
            };
          }
        }
        const script = buildBatchedRemoteScript(plan.remoteTasks, pregen);
        const scriptFile = path.join(root, "target", `dev-check-remote-${process.pid}-${Date.now()}.sh`);
        mkdirSync(path.dirname(scriptFile), { recursive: true });
        writeFileSync(scriptFile, script);
        const argv = [compute, "--need", "os=linux"];
        if (!pregen && plan.remoteTasks.some((t) => t.needsPdb)) {
          const inputs = resolvePdbInputJson(loadSpec().pdbSha256);
          if (inputs) argv.push("--inputs", inputs);
        }
        argv.push("--file", scriptFile);
        let r: { code: number; out: string; ms: number };
        try {
          r = await runSpawn(argv, root);
        } finally {
          try { rmSync(scriptFile, { force: true }); } catch {}
        }
        const sections = parseBatchedRemoteOutput(r.out);
        if (sections.length === 0) {
          return [{
            name: "remote-rust",
            ok: r.code === 0,
            ms: Math.round(performance.now() - s0),
            summary: r.code === 0 ? "ok" : `compute exited ${r.code}`,
            details: r.code === 0 ? undefined : formatCargoErrors(r.out, 60),
          }];
        }
        const byId = new Map(sections.map((s) => [s.id, s]));
        return plan.remoteTasks.map((t) => {
          const sec = byId.get(t.id);
          if (!sec) return { name: t.label, ok: false, ms: r.ms, summary: "missing remote section" };
          const ok = sec.exitCode === 0;
          const errCount = (sec.output.match(/^error(?:\[E\d+\])?:/gm) ?? []).length;
          const testMatch = sec.output.match(/test result: \w+\. (\d+) passed; (\d+) failed/);
          const summary = ok
            ? testMatch ? `clean, ${testMatch[1]} passed` : "clean"
            : `${errCount ? `${errCount} compile error(s)` : ""}${testMatch && Number(testMatch[2]) > 0 ? `${errCount ? ", " : ""}${testMatch[2]} test failed` : ""}` || `exit ${sec.exitCode}`;
          return {
            name: t.label,
            ok,
            ms: r.ms,
            summary,
            details: ok ? undefined : formatCargoErrors(sec.output, 80),
          };
        });
      })(),
    );
  }

  const nested = await Promise.all(promises);
  const steps = nested.flat();
  return { ok: steps.every((s) => s.ok), totalMs: Math.round(performance.now() - t0), steps };
}

export async function main(args: string[]): Promise<number> {
  const json = wantsJson(args);
  const dryRun = args.includes("--dry-run");
  const all = args.includes("--all");
  const workingOnly = args.includes("--working-only");
  const filter = flagValue(args, "--filter");
  const valueFlags = new Set(["--filter"]);
  const explicit = args.filter((a, i, arr) => !a.startsWith("--") && !valueFlags.has(arr[i - 1] ?? ""));

  if (args.includes("--help") || args.includes("-h")) {
    console.log("usage: openark dev-check [file...] [--filter <test>] [--working-only] [--all] [--dry-run] [--json]");
    console.log("Checks every affected platform (game API, hygiene, Windows client, Linux server + tests, TypeScript) in parallel.");
    return 0;
  }

  const files = explicit.length ? explicit : detectChangedFiles(workingOnly);
  const plan = planDevChecks(files, { filter, all });

  if (dryRun) {
    if (json) console.log(JSON.stringify(plan, null, 2));
    else {
      console.log(`dev-check dry-run (${plan.files.length} file(s)):`);
      console.log(`  api=${plan.runApi} hygiene=${plan.runHygiene} perf=${plan.runPerf} ts=[${plan.tsRoots.join(",")}] bunTests=${plan.bunTests.length}`);
      for (const t of plan.remoteTasks) console.log(`  remote ${t.label}: ${t.shell}`);
    }
    return 0;
  }

  if (!plan.runApi && !plan.runHygiene && !plan.runPerf && !plan.tsRoots.length && !plan.bunTests.length && !plan.remoteTasks.length) {
    if (json) console.log(JSON.stringify({ ok: true, totalMs: 0, steps: [], note: "no changed files to check" }));
    else console.log("dev-check: no changed files to check (pass file paths or --all)");
    return 0;
  }

  const res = await runDevCheck(plan);
  if (json) {
    console.log(JSON.stringify(res, null, 2));
    return res.ok ? 0 : 1;
  }

  console.log(`dev-check (${plan.files.length} file(s))`);
  for (const s of res.steps) {
    const tag = s.ok ? "ok  " : "FAIL";
    const dur = s.ms >= 1000 ? `${(s.ms / 1000).toFixed(1)} s` : `${s.ms} ms`;
    console.log(`${tag} ${s.name.padEnd(36)} ${dur.padStart(7)}  ${s.summary}`);
    if (s.details) console.log(s.details);
  }
  const failCount = res.steps.filter((s) => !s.ok).length;
  console.log(`RESULT: ${res.ok ? "PASS" : `FAIL (${failCount} check(s) failed)`} in ${(res.totalMs / 1000).toFixed(1)} s`);
  return res.ok ? 0 : 1;
}

if (import.meta.main) {
  process.exit(await main(process.argv.slice(2)).catch((e) => commandError(String(e), wantsJson(process.argv.slice(2)))));
}
