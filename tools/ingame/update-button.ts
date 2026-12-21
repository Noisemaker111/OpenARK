// `openark ingame update-button`: the retired accept rig's `update-button-offers-latest` scenario as a probe.
// Cross-builds this checkout's ark-patcher on the test host stamped OPENARK_RELEASE_TAG=v0.1.0 (an old app), runs
// `ark-patcher.exe update check --json` under Wine with a scratch LOCALAPPDATA, and asserts it reports v0.1.0,
// offers an update, and offers a tag at least GitHub's newest non-prerelease release (fetched here via `gh`,
// falling back to the GitHub latest-release API). The update JSON is written as a capture.
import { spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { shQuote, SSH_HOST, sshRun } from "../../ark-render/tools/lib/ssh.ts";
import { versionCode } from "../release-version.ts";
import { liveHosts, resolveHost } from "./proof.ts";
import { buildInstallerExe, fetchRunFile, INSTALLER_EXE, syncInstallerWorkspace } from "./installer-ws.ts";

const root = resolve(import.meta.dir, "../..");
/** The old stamp the accept scenario built with. */
export const OLD_TAG = "v0.1.0";
const REPO_SLUG = "Noisemaker111/OpenARK";

/** The vX.Y.Z inside a release tag (`v0.1.19`, `payload-v0.1.19`), or null. */
export function tagVersion(tag: string): string | null {
  return /v\d+\.\d+\.\d+/.exec(tag)?.[0] ?? null;
}

/** True when the offered tag's version is at least `latest`'s (both may carry prefixes like `payload-`). */
export function offeredAtLeast(offered: string, latest: string): boolean {
  const a = tagVersion(offered);
  const b = tagVersion(latest);
  return Boolean(a && b && versionCode(a) >= versionCode(b));
}

/** GitHub's newest non-prerelease tag: `gh release list` first, the latest-release API as fallback. */
export async function newestStableTag(say: (s: string) => void): Promise<string | null> {
  const gh = spawnSync("gh", ["release", "list", "--repo", REPO_SLUG, "--exclude-pre-releases", "--limit", "1", "--json", "tagName", "--jq", ".[0].tagName"], { cwd: root, encoding: "utf8", timeout: 60_000 });
  const fromGh = gh.stdout?.trim();
  if (gh.status === 0 && fromGh && tagVersion(fromGh)) return fromGh;
  say(`gh release list unavailable (exit ${gh.status}); falling back to the GitHub latest-release API`);
  try {
    const r = await fetch(`https://api.github.com/repos/${REPO_SLUG}/releases/latest`, { headers: { accept: "application/vnd.github+json" }, signal: AbortSignal.timeout(30_000) });
    if (!r.ok) return null;
    const j = (await r.json()) as { tag_name?: string; prerelease?: boolean; draft?: boolean };
    return j.tag_name && !j.prerelease && !j.draft ? j.tag_name : null;
  } catch {
    return null;
  }
}

/** The remote Wine run: the stamped exe against a scratch LOCALAPPDATA, JSON captured to the run dir. */
export function updateCheckScript(run: string): string {
  return `set -u
RUN=${shQuote(run)}
rm -rf "$RUN"
mkdir -p "$RUN/app" "$RUN/appdata/OpenARK" "$RUN/home" "$RUN/out"
cp ${shQuote(INSTALLER_EXE)} "$RUN/app/ark-patcher.exe"
export WINEPREFIX=/srv/ark/.cache/wine-test-prefix WINEDEBUG=-all WINEDLLOVERRIDES=mscoree,mshtml= HOME="$RUN/home"
ZAPP="Z:$(printf %s "$RUN/appdata" | sed 's|/|\\\\|g')"
cd "$RUN/app"
LOCALAPPDATA="$ZAPP" timeout 300 wine ark-patcher.exe update check --json > "$RUN/out/update-check.json" 2> "$RUN/out/update-check.err"
echo "UPDATE_CHECK_EXIT=$?"
cat "$RUN/out/update-check.err"`;
}

export async function updateButtonStep(_args: string[]): Promise<number> {
  const live = liveHosts();
  if (live.includes(SSH_HOST) || live.includes(resolveHost(SSH_HOST))) {
    console.error(`refusing: ARK_SSH_HOST=${SSH_HOST} is the live game host`);
    return 2;
  }
  const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
  const run = `/srv/ark/ingame-installer-join/${stamp}-update`;
  const out = join(root, "target", "bench", `${stamp}-ingame-update-button`);
  mkdirSync(out, { recursive: true });
  const t0 = Date.now();
  const say = (s: string) => console.log(`[ingame update-button ${Math.round((Date.now() - t0) / 1000)}s] ${s}`);
  try {
    const latestTag = await newestStableTag(say);
    if (!latestTag) {
      console.log("update-button: FAILED: could not fetch GitHub's newest stable release (gh and the API both unavailable)");
      return 1;
    }
    say(`GitHub's newest stable release is ${latestTag}`);
    if (!(await syncInstallerWorkspace(say))) return 1;
    const built = await buildInstallerExe(say, OLD_TAG);
    if (!built) return 1;
    say(`ark-patcher.exe stamped ${OLD_TAG} sha256 ${built.sha256.slice(0, 16)} (${built.size} bytes)`);
    interface UpdateCheckJson {
      current_version?: string;
      update_available?: boolean;
      latest?: { tag?: string; kind?: string } | null;
    }
    // The feeds are live network: a truncated release-list download ("Incomplete release download") is
    // transient (seen once under load, 2026-12-21), so retry with a fresh scratch up to 3 attempts. The
    // assertions below are unchanged: every attempt must still report v0.1.0 and offer the newest tag.
    let jsonText: string | null = null;
    let errText: string | null = null;
    let outJson: UpdateCheckJson | null = null;
    for (let attempt = 1; attempt <= 3 && !outJson; attempt++) {
      const r = await sshRun(`bash -c ${shQuote(updateCheckScript(run))}`, { capture: true });
      const text = `${r.stdout}${String(r.stderr ?? "")}`;
      process.stdout.write(text);
      jsonText = await fetchRunFile(`${run}/out/update-check.json`);
      errText = await fetchRunFile(`${run}/out/update-check.err`);
      try {
        outJson = jsonText ? (JSON.parse(jsonText) as UpdateCheckJson) : null;
      } catch {}
      if (!outJson && attempt < 3) say(`update check attempt ${attempt} produced no JSON; retrying`);
    }
    if (jsonText) writeFileSync(join(out, "update-check.json"), jsonText);
    if (errText) writeFileSync(join(out, "update-check.err.txt"), errText);
    const problems: string[] = [];
    if (!outJson) problems.push(`update check produced no parseable JSON (exit line above; stderr: ${(errText ?? "").trim().slice(0, 300)})`);
    else {
      if (!outJson.current_version?.startsWith(OLD_TAG)) problems.push(`current_version=${String(outJson.current_version)} (want ${OLD_TAG})`);
      if (outJson.update_available !== true || !outJson.latest?.tag) problems.push(`update_available=${String(outJson.update_available)} latest=${JSON.stringify(outJson.latest ?? null)} (want an offered update)`);
      else if (!offeredAtLeast(outJson.latest.tag, latestTag)) problems.push(`offered ${outJson.latest.tag} is older than GitHub's newest stable ${latestTag}`);
    }
    if (!problems.length && outJson) {
      console.log(`update-button: current_version=${outJson.current_version}`);
      console.log(`update-button: update_available=true latest=${outJson.latest!.tag} kind=${outJson.latest!.kind ?? "?"}`);
      console.log(`update-button: offered ${outJson.latest!.tag} >= GitHub newest ${latestTag}`);
      console.log("update-button: passed");
      return 0;
    }
    if (outJson) {
      console.log(`update-button: current_version=${String(outJson.current_version)} update_available=${String(outJson.update_available)} latest=${JSON.stringify(outJson.latest ?? null)}`);
    }
    console.log(`update-button: offered nothing at/above GitHub newest ${latestTag}`);
    for (const p of problems) console.log(`update-button: FAILED: ${p}`);
    console.log("update-button: FAILED");
    return 1;
  } finally {
    await sshRun(`rm -rf ${shQuote(run)}`, { capture: true }).catch(() => {});
  }
}
