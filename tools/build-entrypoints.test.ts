import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { posix, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const read = (path: string) => readFileSync(resolve(ROOT, path), "utf8");

describe("Blood build and check cache entrypoints", () => {
  test("setup-blood restores the 0.0.28 package cache, not the pre-0.0.28 paths", () => {
    const action = Bun.YAML.parse(read(".github/actions/setup-blood/action.yml")) as {
      runs: { steps: { uses?: string; with?: { path?: string; key?: string } }[] };
    };
    const pkgCache = action.runs.steps.find((s) => s.uses === "actions/cache@v4" && s.with?.path?.includes("pkgs"));
    expect(pkgCache?.with?.path?.trim()).toBe("~/.cache/blood/v1/pkgs");
    expect(pkgCache?.with?.path).not.toContain("~/.cache/blood/pkgs/");
    expect(pkgCache?.with?.path).not.toContain(".blood/pkgs");
  });

  test("warm and server-list caches keep Blood's shared compiled-object cache", () => {
    for (const file of [".github/workflows/warm.yml", ".github/workflows/server-list.yml"]) {
      expect(read(file)).not.toContain("rm -rf ~/.cache/blood/objs");
    }
  });

  test("the stock-answer comparer is built from its own entry, not the game client", () => {
    const main = read("blood-ark-client/main.blood");
    expect(main).not.toContain("cmd_stock_answers");
    expect(read("blood-ark-client/stock_cli.blood")).toContain("blood_ark_client.cmd_stock_answers");
    expect(read("tools/client-answers.sh")).toContain("blood build --dev blood_ark_client_stock.main");
    expect(read("tools/prove-player-copy.sh")).toContain("blood build --dev blood_ark_client_stock.main");
    expect(read("truth-pack/score.ts")).toContain('"blood_ark_client_stock.main"');
  });

  test("scripts build the BP-VM CLI from its moved production package and key its cache on it", () => {
    const scripts = read(".github/workflows/scripts.yml");
    expect(scripts).toContain("build bin/blood-ark-bpvm bpvm");
    expect(scripts).not.toContain("build blood-ark-bpvm bpvm");
    expect(scripts).toContain("'bin/blood-ark-bpvm/**'");
    expect(read("tools/script-answers.sh")).toContain("bin/blood-ark-bpvm/*.blood");
    expect(read(".github/workflows/trunk.yml")).toContain("tools/score-runs.py scripts");
  });

  test("warm's rebuild-from-nothing keeps the verified package cache", () => {
    const warm = read(".github/workflows/warm.yml");
    expect(warm).not.toContain("blood-ark-bpvm/.blood ~/.cache/blood\n");
    expect(warm).toContain(
      "rm -rf blood-ark-server/.blood blood-ark-bpvm/.blood ~/.cache/blood/v1/ws ~/.cache/blood/objs ~/.cache/blood/toolchain ~/.cache/blood/plan.key",
    );
  });
});

type BloodPackage = { dir: string; entry?: string; deps: string[] };
const repoPackages = ((): Map<string, BloodPackage> => {
  const listed = Bun.spawnSync(["git", "ls-files", "-z"], { cwd: ROOT }).stdout.toString();
  const packages = new Map<string, BloodPackage>();
  for (const file of listed.split("\0").filter((f) => f.endsWith("/package.blood") || f === "package.blood")) {
    const dir = file.replace(/\/?package\.blood$/, "");
    const text = read(file);
    const entry = /^\s*entry:\s*"([^"]+)"/m.exec(text)?.[1];
    const deps = [...text.matchAll(/\.Path\s*\{\s*path:\s*"([^"]+)"/g)].map((m) =>
      posix.normalize(posix.join(dir, m[1]!)),
    );
    packages.set(dir, { dir, entry, deps });
  }
  return packages;
})();
const workspaceMembers = [.../members:\s*\[([^\]]*)\]/s.exec(read("workspace.blood"))![1]!.matchAll(/"([^"]+)"/g)].map((m) => m[1]!);
const coveredByPattern = (dir: string, patterns: string[]) =>
  patterns.some((p) => p === dir || dir.startsWith(`${p}/`) || p.startsWith(`${dir}/`));
const includesPackage = (dir: string, patterns: string[]) =>
  patterns.some((p) => p === dir || dir.startsWith(`${p}/`) || p.startsWith(`${dir}/`));

describe("workspace build manifests and sparse checkouts", () => {
  test("every default build of a workspace package targets one with a production entry", () => {
    const files = [
      ...new Bun.Glob(".github/workflows/*.yml").scanSync({ cwd: ROOT }),
      ...new Bun.Glob("tools/*.sh").scanSync({ cwd: ROOT }),
      ...new Bun.Glob("openark-blood-ui/*.ps1").scanSync({ cwd: ROOT }),
      "truth/score.ts",
      "truth-pack/score.ts",
    ];
    for (const file of files) {
      const text = read(file);
      for (const m of text.matchAll(/\(\s*cd\s+([A-Za-z0-9_./-]+)[^)]{0,400}?blood\s+build\b([^)\n]*)/g)) {
        const dir = m[1]!;
        const pkg = repoPackages.get(dir);
        if (!pkg) continue;
        const args = m[2]!;
        const explicit = /\b[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)+\b/.exec(args);
        if (!explicit) expect(pkg.entry, `${file}: default blood build in ${dir} needs entry`).toBeTruthy();
      }
      for (const m of text.matchAll(/Set-Location\s+\(Join-Path\s+\$BuildDir\s+"([^"]+)"\)[^]*?blood\s+build\s+--release([^\n]*)/g)) {
        const dir = m[1]!;
        const pkg = repoPackages.get(dir);
        if (pkg) expect(pkg.entry, `${file}: default blood build in ${dir} needs entry`).toBeTruthy();
      }
      for (const m of text.matchAll(/\bbuild\s+((?:bin\/)?[A-Za-z0-9_][A-Za-z0-9_./-]*)\s+\S+/g)) {
        const dir = m[1]!;
        const pkg = repoPackages.get(dir);
        if (pkg) expect(pkg.entry, `${file}: build helper target ${dir} needs entry`).toBeTruthy();
      }
      for (const line of text.split("\n")) {
        if (/^\s*#/.test(line) || /\becho\b/.test(line)) continue;
        for (const m of line.matchAll(/blood\s+build\b([^\n]*)/g)) {
          const args = m[1]!;
          if (/\b[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)+\b/.test(args)) continue;
          for (const token of args.split(/\s+/).map((s) => s.replace(/^["']|["']$/g, ""))) {
            const pkg = repoPackages.get(token);
            if (pkg) expect(pkg.entry, `${file}: blood build ${token} needs entry`).toBeTruthy();
          }
        }
      }
      const serverPackage = /export const SERVER_PACKAGE\s*=\s*"([^"]+)"/.exec(text)?.[1];
      if (serverPackage) expect(repoPackages.get(serverPackage)?.entry, `${file}: server CLI package needs entry`).toBeTruthy();
    }
    for (const pkg of repoPackages.values()) {
      if (pkg.dir.startsWith("bin/")) expect(pkg.entry, `${pkg.dir}: production CLI wrapper needs entry`).toBeTruthy();
    }
    // The Windows client mirror must copy every path dependency and declare it in its mirrored workspace.
    const ps = read("openark-blood-ui/package-client.ps1");
    const copied = [.../\$packages\s*=\s*@\(([^)]*)\)/s.exec(ps)![1]!.matchAll(/"([^"]+)"/g)].map((m) => m[1]!);
    const mirror = /members:\s*\[([^\]]*)\]/s.exec(ps)?.[1]?.replace(/""/g, '"') ?? "";
    const declared = [...mirror.matchAll(/"([^"]+)"/g)].map((m) => m[1]!);
    const reached = new Set<string>(copied);
    const queue = [...copied];
    while (queue.length) {
      const dir = queue.pop()!;
      const pkg = repoPackages.get(dir);
      expect(pkg, `package-client copies missing package ${dir}`).toBeTruthy();
      for (const dep of pkg?.deps ?? []) if (!reached.has(dep)) { reached.add(dep); queue.push(dep); }
    }
    const roots = [...reached].filter((dir) => ![...reached].some((other) => other !== dir && dir.startsWith(`${other}/`)));
    for (const dir of roots) expect(copied, `package-client must copy ${dir}`).toContain(dir);
    for (const dir of reached) expect(declared, `package-client workspace must declare ${dir}`).toContain(dir);
  });

  test("sparse checkouts include every path dependency and every member of a root workspace build", () => {
    for (const file of [...new Bun.Glob(".github/workflows/*.yml").scanSync({ cwd: ROOT })]) {
      const workflow = Bun.YAML.parse(read(file)) as {
        jobs?: Record<string, { steps?: { with?: { "sparse-checkout"?: string }; run?: string; "working-directory"?: string }[] }>;
      };
      for (const [jobName, job] of Object.entries(workflow.jobs ?? {})) {
        const steps = job.steps ?? [];
        const raw = steps.map((s) => s.with?.["sparse-checkout"]).find((s) => s !== undefined);
        if (!raw) continue;
        const patterns = raw.split("\n").map((s) => s.trim()).filter((s) => s && !s.startsWith("#"));
        const full = patterns.some((p) => p === "/*" || p === "*");
        const runs = steps
          .filter((s) => !s["working-directory"] || s["working-directory"] === ".")
          .map((s) => s.run ?? "")
          .join("\n");
        if (!full) {
          const included = [...repoPackages.keys()].filter((dir) => includesPackage(dir, patterns));
          for (const dir of included) {
            for (const dep of repoPackages.get(dir)?.deps ?? []) {
              expect(
                patterns.some((p) => p === dep || dep.startsWith(`${p}/`)),
                `${file} ${jobName}: sparse checkout for ${dir} omits dependency ${dep}`,
              ).toBe(true);
            }
          }
          if (/\bblood\s+(?:build|test|check)\b/.test(runs) && !/\(cd\s/.test(runs)) {
            for (const member of workspaceMembers) {
              expect(coveredByPattern(member, patterns), `${file} ${jobName}: root Blood command omits workspace member ${member}`).toBe(true);
            }
          }
        }
      }
    }
  });
});
