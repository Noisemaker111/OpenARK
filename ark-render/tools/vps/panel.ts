// `vps.ts panel`: put this checkout's panel (`ark`, plus the `arkswarm` the gate starts) live on the host
// without a full release. Maps are separate units (ark-map@*) and keep running; only the website/API
// restarts (~1 s).
//
//   bun tools/vps.ts panel [--dry-run] [--bin <host path to ark from this run's `vps live` build>]
//
// Steps, each one timed line:
//   build    `ark` + `arkswarm` in this checkout's live workspace (buildGateTools), an immutable gate-<hash12>/ dir
//   install  keep the running binary as /srv/ark/releases/ark.prev (+ arkswarm.prev), atomic mv into /srv/ark/bin,
//            `systemctl restart ark-panel`, wait for /api/auth/info; on failure put ark.prev back and restart again
// The release pointer (releases/live.json) is not touched: `ark release` still owns full releases and
// their rollback. Same steps as the legacy post-receive install, minus the libraries.
import { checkPanelDistFreshness } from "../lib/panel-dist.ts";
import { REPO, shQuote, sshRun } from "../lib/ssh.ts";
import { checkWithLiveGuard, parseRollbackFlags, recordWithLiveGuard } from "../lib/live-guard.ts";
import { buildGateTools } from "./live.ts";

export interface PanelInstallResult {
  state: "installed" | "same" | "rolled-back" | "failed";
  oldHash: string;
  newHash: string;
  restartMs: number | null;
  detail: string;
}

/** Parses the install script's last PANEL_* line. */
export function parsePanelInstall(out: string): PanelInstallResult {
  const m = out.match(/^PANEL_(OK|SAME|ROLLED_BACK) ([0-9a-f]{64}|-) ([0-9a-f]{64})(?: (\d+))?$/m);
  if (!m) return { state: "failed", oldHash: "", newHash: "", restartMs: null, detail: out.trim().split(/\r?\n/).slice(-15).join("\n") };
  const state = m[1] === "OK" ? "installed" : m[1] === "SAME" ? "same" : "rolled-back";
  const detail = state === "rolled-back" ? out.trim().split(/\r?\n/).slice(-15).join("\n") : "";
  return { state, oldHash: m[2]!, newHash: m[3]!, restartMs: m[4] ? Number(m[4]) : null, detail };
}

/**
 * Restarts ark-panel as the `ark` user. The polkit rule from deploy/cpu-priority.sh lets `ark`
 * restart ark-panel (and ark-map@*) with no password, so plain `systemctl restart` is the path;
 * serve waits for running map jobs, then exits, and Restart=always starts the new binary 3 s later.
 * (The old SIGTERM-MainPID fallback existed only because that rule was missing on the box.)
 */
const PANEL_RESTART = `restart_panel() {
  systemctl --no-ask-password restart ark-panel
}`;

/** The host-side install: backup, atomic swap, restart, health wait (new MainPID runs the new binary), rollback on failure. */
export function panelInstallScript(ark: string, swarm: string, dryRun: boolean, gitSha = ""): string {
  return `set -uo pipefail
A=/srv/ark; new=${shQuote(ark)}; sw=${shQuote(swarm)}; git_sha=${shQuote(gitSha)}
[ -x "$new" ] && [ -x "$sw" ] || { echo "built panel missing: $new $sw"; exit 1; }
newh=$(sha256sum "$new" | cut -c1-64)
oldh=$( [ -f "$A/bin/ark" ] && sha256sum "$A/bin/ark" | cut -c1-64 || echo -)
if [ "$oldh" = "$newh" ]; then echo "PANEL_SAME $oldh $newh"; exit 0; fi
${dryRun ? `echo "would install $new over $A/bin/ark and restart ark-panel"; echo "PANEL_SAME $oldh $newh"; exit 0` : ""}
mkdir -p "$A/releases"
if [ -f "$A/bin/ark" ]; then install -m 755 "$A/bin/ark" "$A/releases/ark.prev.tmp" && mv "$A/releases/ark.prev.tmp" "$A/releases/ark.prev"; fi
if [ -f "$A/bin/arkswarm" ]; then install -m 755 "$A/bin/arkswarm" "$A/releases/arkswarm.prev.tmp" && mv "$A/releases/arkswarm.prev.tmp" "$A/releases/arkswarm.prev"; fi
install -m 755 "$new" "$A/bin/ark.new" && mv "$A/bin/ark.new" "$A/bin/ark"
install -m 755 "$sw" "$A/bin/arkswarm.new" && mv "$A/bin/arkswarm.new" "$A/bin/arkswarm"
${PANEL_RESTART}
t0=$(date +%s%3N)
if restart_panel && watch-run wait --http http://127.0.0.1:8080/api/auth/info --stall 15 --quiet && systemctl is-active --quiet ark-panel \\
  && [ "$(sha256sum /proc/$(systemctl show -p MainPID --value ark-panel)/exe 2>/dev/null | cut -c1-64)" = "$newh" ]; then
  printf '{"sha":"%s","sha256":"%s","installed_at":"%s","source":"vps-panel"}\\n' "\${git_sha:-unknown}" "$newh" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" > "$A/releases/current.json.tmp" && mv "$A/releases/current.json.tmp" "$A/releases/current.json"
  echo "PANEL_OK $oldh $newh $(( $(date +%s%3N) - t0 ))"; exit 0
fi
journalctl -u ark-panel -n 20 --no-pager 2>&1 || true
if [ -f "$A/releases/ark.prev" ]; then
  install -m 755 "$A/releases/ark.prev" "$A/bin/ark.rb" && mv "$A/bin/ark.rb" "$A/bin/ark"
  [ -f "$A/releases/arkswarm.prev" ] && install -m 755 "$A/releases/arkswarm.prev" "$A/bin/arkswarm.rb" && mv "$A/bin/arkswarm.rb" "$A/bin/arkswarm"
  restart_panel || true
fi
echo "PANEL_ROLLED_BACK $oldh $newh"; exit 1
`;
}

/** `arkswarm` sits beside the `ark` binary in a gate dir (`<dir>/arkswarm`). */
export function swarmFromBin(bin: string): string {
  const clean = bin.replace(/\/+$/, "");
  const slash = clean.lastIndexOf("/");
  if (slash < 0) throw new Error(`--bin ${bin}: expected a host path to the ark binary (e.g. <gate dir>/ark)`);
  return `${clean.slice(0, slash)}/arkswarm`;
}

/** Parses `panel [--dry-run] [--bin <host ark path>]`. `--bin` reuses a binary built earlier in the same run. */
export function parsePanelArgs(args: string[]): { bin?: string; dryRun: boolean } {
  const i = args.indexOf("--bin");
  const bin = i >= 0 ? args[i + 1] : undefined;
  if (i >= 0 && !bin) throw new Error("panel --bin: expected a host path to the ark binary built earlier in this run");
  if (bin) swarmFromBin(bin); // validates it is a path
  return { bin, dryRun: args.includes("--dry-run") };
}

export async function cmdPanel(args: string[]) {
  if (args.includes("--help") || args.includes("-h")) {
    console.log("usage: bun tools/vps.ts panel [--dry-run] [--bin <host ark path>]   (this checkout's ark + arkswarm into /srv/ark/bin; restarts only ark-panel)");
    return;
  }
  let parsed: ReturnType<typeof parsePanelArgs>;
  try {
    parsed = parsePanelArgs(args);
  } catch (e) {
    console.error((e as Error).message);
    process.exit(2);
  }
  const { dryRun, bin } = parsed;
  const dist = checkPanelDistFreshness(REPO);
  if (!dist.ok) {
    console.error(`[panel] REFUSED: ${dist.message}`);
    process.exit(1);
  }
  const rb = parseRollbackFlags(args);
  const t0 = performance.now();
  const say = (s: string) => console.log(`[${((performance.now() - t0) / 1000).toFixed(1).padStart(5)}s] ${s}`);
  try {
    let guardChecked: ReturnType<typeof checkWithLiveGuard> | null = null;
    if (!dryRun) {
      const curProbe = await sshRun("cat /srv/ark/releases/current.json 2>/dev/null || true", { capture: true });
      let liveSha: string | null = null;
      try {
        const cur = JSON.parse(String(curProbe.stdout).trim()) as { full_sha?: string; sha?: string };
        liveSha = cur.full_sha || cur.sha || null;
      } catch {}
      guardChecked = checkWithLiveGuard({
        repo: REPO,
        target: "openark/panel",
        liveSha,
        requireClean: true,
        rollback: rb.rollback,
        reason: rb.reason,
        noFetch: rb.noFetch,
      });
      say(`live-guard ok: ${guardChecked.action} ${guardChecked.candidate?.slice(0, 9)} (live ${guardChecked.live?.slice(0, 9) ?? "none"})`);
    }
    let b: { ark: string; swarm: string; compiled: string };
    if (bin) {
      const swarm = swarmFromBin(bin);
      const check = await sshRun(`test -x ${shQuote(bin)} && test -x ${shQuote(swarm)}`, { capture: true });
      if (check.status !== 0) throw new Error(`panel --bin ${bin}: ${bin} / ${swarm} is not executable on the host (same-run reuse needs the exact binary \`vps live\` just built)`);
      b = { ark: bin, swarm, compiled: "reused same-run build (--bin)" };
      say(`panel build: skipped duplicate build, reusing ${bin} (--bin)`);
    } else {
      b = await buildGateTools();
      say(`panel build: ${b.compiled}; ${b.ark}`);
    }
    const headSha = Bun.spawnSync(["git", "rev-parse", "--short=12", "HEAD"], { cwd: REPO }).stdout.toString().trim();
    const r = await sshRun(`bash -c ${shQuote(panelInstallScript(b.ark, b.swarm, dryRun, headSha))} 2>&1`, { capture: true });
    const res = parsePanelInstall(String(r.stdout));
    const short = (h: string) => h.slice(0, 12);
    if (res.state === "installed") {
      if (guardChecked?.candidate) {
        recordWithLiveGuard({
          repo: REPO,
          target: "openark/panel",
          commit: guardChecked.candidate,
          prevCommit: guardChecked.live,
          action: rb.rollback ? "rollback" : "deploy",
          reason: rb.reason,
          artifactSha256: res.newHash,
        });
      }
      say(`panel installed: ark ${short(res.oldHash)} -> ${short(res.newHash)}, ark-panel healthy ${res.restartMs} ms after restart (previous kept as /srv/ark/releases/ark.prev)`);
    } else if (res.state === "same") say(dryRun ? `panel dry run: live ark ${short(res.oldHash)}, would install ${short(res.newHash)}` : `panel already live: ark ${short(res.newHash)}`);
    else {
      if (res.state === "rolled-back" && guardChecked?.live && guardChecked.candidate) {
        recordWithLiveGuard({
          repo: REPO,
          target: "openark/panel",
          commit: guardChecked.live,
          prevCommit: guardChecked.candidate,
          action: "auto-rollback",
          reason: "ark-panel health check failed",
        });
      }
      say(`panel ${res.state}: ${res.state === "rolled-back" ? `new ark ${short(res.newHash)} failed its health check; ${short(res.oldHash)} restored` : "install failed"}\n${res.detail}`);
      process.exit(1);
    }
  } catch (e) {
    console.error((e as Error).message);
    process.exit(1);
  }
}
