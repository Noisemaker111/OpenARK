// Worktree-safe web frontend runner (`vps.ts web`) with 0 ms NTFS node_modules junctions, plus fast `vps.ts context` brief helper.
import { spawnSync } from "node:child_process";
import { existsSync, lstatSync, mkdirSync, symlinkSync } from "node:fs";
import { join, resolve } from "node:path";
import { mainCheckout } from "../lib/env.ts";
import { repoRelativePath, toPosixPath } from "../lib/repo-paths.ts";
import { REPO } from "../lib/ssh.ts";
import { discoverWorkspace, isWindowsOnlyCrate } from "./workspace.ts";

export interface EnsureNodeModulesResult {
  action: "present" | "junction" | "missing";
  path: string;
  target?: string;
}

/** True when `nodeModulesDir` already contains a working `tsc` binary (handles Windows `.exe`/`.cmd` and POSIX). */
export function hasTscBin(nodeModulesDir: string): boolean {
  const binDir = join(nodeModulesDir, ".bin");
  return (
    existsSync(join(binDir, "tsc.exe")) ||
    existsSync(join(binDir, "tsc.cmd")) ||
    existsSync(join(binDir, "tsc"))
  );
}

/**
 * Ensures `crates/panel/web/node_modules` exists in `repoDir`.
 * In a git worktree where `node_modules` is absent, creates an instant 0 ms NTFS junction
 * (`cmd /c mklink /J` on Windows, symlink on POSIX) pointing at the main checkout's `node_modules`.
 */
export function ensureWebNodeModules(
  repoDir = REPO,
  mainDir = mainCheckout(repoDir),
): EnsureNodeModulesResult {
  const webDir = join(repoDir, "crates", "panel", "web");
  const wtNm = join(webDir, "node_modules");
  if (hasTscBin(wtNm)) {
    return { action: "present", path: wtNm };
  }

  const mainNm = join(mainDir, "crates", "panel", "web", "node_modules");
  const isWorktree = resolve(repoDir).toLowerCase() !== resolve(mainDir).toLowerCase();
  if (isWorktree && hasTscBin(mainNm)) {
    mkdirSync(webDir, { recursive: true });
    // Avoid failing if an empty/broken directory isn't there; only link when wtNm doesn't exist.
    let wtExists = false;
    try {
      lstatSync(wtNm);
      wtExists = true;
    } catch {}
    if (!wtExists) {
      if (process.platform === "win32") {
        const r = spawnSync("cmd", ["/c", "mklink", "/J", wtNm, mainNm], {
          encoding: "utf8",
          windowsHide: true,
        });
        if (r.status === 0 && hasTscBin(wtNm)) {
          return { action: "junction", path: wtNm, target: mainNm };
        }
      } else {
        symlinkSync(mainNm, wtNm, "dir");
        if (hasTscBin(wtNm)) {
          return { action: "junction", path: wtNm, target: mainNm };
        }
      }
    }
  }

  return { action: "missing", path: wtNm };
}

export async function cmdWeb(args: string[]) {
  const action = args[0] || "check";
  const passArgs = args.slice(1).filter((a) => a !== "--");
  if (!["check", "build", "dev", "install"].includes(action)) {
    console.error(`Unknown web action '${action}'. Expected: check, build, dev, install`);
    process.exit(1);
  }

  const webDir = join(REPO, "crates", "panel", "web");
  if (!existsSync(join(webDir, "package.json"))) {
    console.error(`[web] missing ${join(webDir, "package.json")}`);
    process.exit(1);
  }

  const t0 = performance.now();
  if (action === "install") {
    const r = spawnSync("bun", ["install", ...passArgs], { cwd: webDir, stdio: "inherit" });
    process.exit(r.status ?? 1);
  }

  const nm = ensureWebNodeModules(REPO);
  if (nm.action === "junction") {
    console.log(`[web] linked worktree node_modules -> ${nm.target} in ${Math.round(performance.now() - t0)} ms`);
  } else if (nm.action === "missing") {
    console.log("[web] node_modules missing in worktree and main checkout; running bun install...");
    const inst = spawnSync("bun", ["install"], { cwd: webDir, stdio: "inherit" });
    if (inst.status !== 0) process.exit(inst.status ?? 1);
  }

  const r = spawnSync("bun", ["run", action, ...passArgs], { cwd: webDir, stdio: "inherit" });
  const secs = ((performance.now() - t0) / 1000).toFixed(2);
  console.log(`[web] ${action} ${r.status === 0 ? "ok" : "FAILED"} in ${secs} s`);
  process.exit(r.status ?? 1);
}

/** Extracts clean repo-root-relative file/dir paths from `repo-map` stdout lines. */
export function parseRepoMapPaths(out: string): string[] {
  const trimmed = out.trim();
  if (!trimmed) return [];
  return trimmed
    .split(/\r?\n/)
    .map((l) => l.split(/\s+-\s+|\s+\[used by\b|\s+\(\d+\s+matching\b/)[0]?.trim() ?? "")
    .filter((p) => p.length > 0 && !p.startsWith("repo-map") && !p.startsWith("bun "));
}

/** Suggests concise 1-line VPS/local verify commands for matched repo paths and search words. */
export function suggestVerifyCommands(matchedPaths: string[], words: string[], repoDir = REPO): string[] {
  const graph = discoverWorkspace(repoDir);
  const touched = new Set<string>();
  let touchedWeb = false;
  let touchedToolsVps = false;

  const webPrefix = repoRelativePath("crates/panel/web/", repoDir);
  const vpsPrefix = repoRelativePath("tools/vps", repoDir);
  const libPrefix = repoRelativePath("tools/lib/", repoDir);
  const publishClientPath = repoRelativePath("tools/publish-client-dll.ts", repoDir);
  const cratePrefixes = [...graph.members, ...graph.standalone]
    .map((crate) => ({ prefix: repoRelativePath(`${crate.dir}/`, repoDir), pkg: crate.pkg }))
    .sort((a, b) => b.prefix.length - a.prefix.length);

  for (const p of matchedPaths) {
    const norm = toPosixPath(p);
    if (norm.startsWith(webPrefix)) {
      touchedWeb = true;
      continue;
    }
    if (norm.startsWith(vpsPrefix) || norm.startsWith(libPrefix) || norm === publishClientPath) {
      touchedToolsVps = true;
    }
    const hit = cratePrefixes.find((c) => norm.startsWith(c.prefix));
    if (hit) touched.add(hit.pkg);
  }
  for (const w of words) {
    const lw = w.toLowerCase();
    if (lw === "web" || lw === "frontend" || lw === "vite" || lw === "tsx") touchedWeb = true;
    if (lw === "vps" || lw === "ship" || lw === "publish") touchedToolsVps = true;
    const crate = graph.byName.get(w) ?? graph.byName.get(lw);
    if (crate) touched.add(crate.pkg);
  }

  const cmds: string[] = [];
  const winPkgs: string[] = [];
  const linuxPkgs: string[] = [];
  for (const pkg of touched) {
    const meta = graph.byName.get(pkg);
    if (!meta) continue;
    if (isWindowsOnlyCrate(graph, meta)) winPkgs.push(meta.pkg);
    else linuxPkgs.push(meta.pkg);
  }
  if (linuxPkgs.length) cmds.push(`bun tools/vps.ts test ${linuxPkgs.join(" ")}`);
  if (winPkgs.length) {
    cmds.push(`bun tools/vps.ts check ${winPkgs.join(" ")}`);
    cmds.push(`bun tools/vps.ts test ${winPkgs.join(" ")}`);
  }
  if (touchedWeb) cmds.push("bun tools/vps.ts web check");
  if (touchedToolsVps) cmds.push("bun test tools/vps.test.ts");
  if (cmds.length === 0) cmds.push("bun tools/vps.ts test");
  return cmds;
}

export async function cmdContext(args: string[]) {
  if (args.length === 0) {
    console.error("Usage: bun tools/vps.ts context <words...>");
    process.exit(1);
  }
  const t0 = performance.now();
  const r =
    process.platform === "win32"
      ? spawnSync("cmd", ["/c", "repo-map", ...args], { cwd: REPO, encoding: "utf8", windowsHide: true })
      : spawnSync("repo-map", args, { cwd: REPO, encoding: "utf8" });

  const out = (r.stdout || "").trim();
  const lines = out ? out.split(/\r?\n/) : [];
  const matchedPaths = parseRepoMapPaths(out);

  if (out) {
    console.log(lines.slice(0, 20).join("\n"));
    if (lines.length > 20) console.log(`... (${lines.length - 20} more matches)`);
  } else {
    console.log(`[context] repo-map returned no file matches for: ${args.join(" ")}`);
  }
  const cmds = suggestVerifyCommands(matchedPaths, args, REPO);
  console.log(`\nVerify (${Math.round(performance.now() - t0)} ms):`);
  for (const c of cmds) console.log(`  ${c}`);
}
