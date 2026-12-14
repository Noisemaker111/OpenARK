// `openark vps put` (atomic, sha-checked upload) and `openark vps logs` (journal of a map or testmap
// by name, no unit-name guessing), plus caller-relative local paths for every verb that takes one.
import { createHash } from "node:crypto";
import { existsSync, readFileSync, statSync } from "node:fs";
import { basename, isAbsolute, resolve } from "node:path";
import { shQuote, sshRun, undoMsysPaths } from "../lib/ssh.ts";

/**
 * A local path as the caller meant it. `openark` starts vps.ts inside ark-render/, so a relative
 * path resolved against the wrong folder (Dec 14: `vps exec ../target/x.sh` from the repo root was
 * ENOENT). Git Bash exports the caller's folder as PWD (`/c/Users/...`); PowerShell does not, so
 * an existing file is looked for in PWD, then this process's folder, then the repo root.
 */
export function callerPath(p: string, opts: { mustExist?: boolean; pwd?: string | undefined; cwd?: string } = {}): string {
  if (isAbsolute(p) || /^[A-Za-z]:[\\/]/.test(p)) return p;
  const pwd = opts.pwd === undefined ? process.env.PWD : opts.pwd;
  const cwd = opts.cwd ?? process.cwd();
  const fromPwd = pwd ? resolve(msysToWin(pwd), p) : null;
  const candidates = [fromPwd, resolve(cwd, p), resolve(cwd, "..", p)].filter((c): c is string => Boolean(c));
  if (!opts.mustExist) return candidates[0]!;
  return candidates.find((c) => existsSync(c)) ?? candidates[0]!;
}

/** `/c/Users/x` -> `C:/Users/x` (Git Bash PWD); other paths unchanged. */
export function msysToWin(p: string): string {
  const m = p.match(/^\/([A-Za-z])(\/.*)?$/);
  return m && process.platform === "win32" ? `${m[1]!.toUpperCase()}:${m[2] ?? "/"}` : p;
}

/** Host paths `vps put` will not overwrite without `--force`: what live maps and the panel run. */
export const PUT_PROTECTED = [/^\/srv\/ark\/bin\//, /^\/srv\/ark\/maps\//, /^\/usr\//, /^\/etc\//];

/** Remote bash that writes stdin to `dst` atomically and refuses a copy whose sha256 differs. */
export function putScript(dst: string, sha: string, mode?: string): string {
  return [
    "set -euo pipefail",
    `DST=${shQuote(dst)}`,
    'mkdir -p "$(dirname "$DST")"',
    'TMP="$DST.put.$$"',
    'cat > "$TMP"',
    'GOT=$(sha256sum "$TMP" | cut -c1-64)',
    `if [ "$GOT" != ${shQuote(sha)} ]; then rm -f "$TMP"; echo "sha mismatch on host: got $GOT" >&2; exit 3; fi`,
    mode ? `chmod ${shQuote(mode)} "$TMP"` : "",
    'mv -f "$TMP" "$DST"',
    'echo "$GOT $(stat -c%s "$DST")"',
  ].filter(Boolean).join("\n");
}

/** `openark vps put <local> <remote> [--mode 755] [--force]`: upload one file (atomic rename, sha256 checked). */
export async function cmdPut(args: string[]): Promise<number> {
  const pos: string[] = [];
  let mode: string | undefined;
  let force = false;
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    if (a === "--mode" && args[i + 1]) mode = args[++i];
    else if (a === "--force") force = true;
    else if (a.startsWith("-")) {
      console.error(`Unknown option for put: ${a}`);
      return 2;
    } else pos.push(a);
  }
  if (pos.length !== 2) {
    console.error("usage: openark vps put <local-file> <remote-path|remote-dir/> [--mode 755] [--force]");
    return 2;
  }
  const local = callerPath(pos[0]!, { mustExist: true });
  if (!existsSync(local) || !statSync(local).isFile()) {
    console.error(`vps put: ${pos[0]} is not a local file (looked at ${local})`);
    return 1;
  }
  let remote = undoMsysPaths(pos[1]!);
  if (!remote.startsWith("/")) {
    console.error(`vps put: the remote path must be absolute (got ${remote})`);
    return 2;
  }
  if (remote.endsWith("/")) remote += basename(local);
  if (!force && PUT_PROTECTED.some((re) => re.test(remote))) {
    console.error(`vps put: refused ${remote}: live maps or the panel run from there. Ship through openark vps live/panel, or pass --force.`);
    return 1;
  }
  const data = readFileSync(local);
  const sha = createHash("sha256").update(data).digest("hex");
  const t0 = performance.now();
  const r = await sshRun(putScript(remote, sha, mode), { input: data, capture: true });
  if (r.status !== 0) {
    console.error(`vps put failed (exit ${r.status}): ${String(r.stderr).trim() || String(r.stdout).trim()}`);
    return r.status ?? 1;
  }
  console.log(`[vps.ts] put ${local} -> ${remote} (${(data.length / 1024).toFixed(1)} KB, sha256 ${sha.slice(0, 16)}, verified on host) in ${Math.round(performance.now() - t0)} ms`);
  return 0;
}

export interface LogsOpts {
  target: string;
  lines: number;
  since?: string;
  grep?: string;
  until?: string;
  timeoutS: number;
  standby: boolean;
  gameLog: boolean;
}

export function parseLogsArgs(args: string[]): LogsOpts | string {
  const o: LogsOpts = { target: "", lines: 200, timeoutS: 300, standby: false, gameLog: false };
  for (let i = 0; i < args.length; i++) {
    const a = args[i]!;
    const v = () => args[++i];
    if ((a === "-n" || a === "--lines") && args[i + 1]) o.lines = Number(v());
    else if (a === "--since" && args[i + 1]) o.since = v();
    else if (a === "--grep" && args[i + 1]) o.grep = v();
    else if (a === "--until" && args[i + 1]) o.until = v();
    else if (a === "--timeout" && args[i + 1]) o.timeoutS = Number(v());
    else if (a === "--standby") o.standby = true;
    else if (a === "--game-log") o.gameLog = true;
    else if (a.startsWith("-")) return `unknown option for logs: ${a}`;
    else if (!o.target) o.target = a;
    else return `logs takes one map or testmap name (got ${o.target} and ${a})`;
  }
  if (!o.target) return "usage: openark vps logs <map|testmap|panel> [-n 200] [--since '10 min ago'] [--grep <regex>] [--standby] [--game-log] [--until <regex> [--timeout 300]]";
  if (!Number.isFinite(o.lines) || o.lines <= 0) return "-n takes a positive number";
  return o;
}

/**
 * Remote bash for `vps logs`. The unit comes from the name: a testmap is the user unit
 * `ark-test-<name>`, a live map the system unit `ark-map@<Map>` (case-insensitive), `panel` is
 * ark-panel (Dec 14: 9 journalctl calls guessing unit names, user vs system journal).
 * `--until` follows the journal until a line matches (event wait, bounded by --timeout).
 */
export function logsScript(o: LogsOpts): string {
  const grep = o.grep ? ` | grep -E -- ${shQuote(o.grep)}` : "";
  const since = o.since ? ` --since ${shQuote(o.since)}` : "";
  const resolveUnit = `
NAME=${shQuote(o.target)}
REG=/srv/ark/testmaps/registry.json
SCOPE=""; UNIT=""; LOG=""
if [ -f "$REG" ] && python3 -c "import json,sys; sys.exit(0 if sys.argv[1] in json.load(open(sys.argv[2])).get('maps',{}) else 1)" "$NAME" "$REG" 2>/dev/null; then
  SCOPE=--user; UNIT="ark-test-$NAME.service"; LOG="/srv/ark/server/ShooterGame/Saved/Logs/TestMap_$NAME.log"
elif [ "$NAME" = panel ] || [ "$NAME" = ark-panel ]; then
  UNIT=ark-panel.service
else
  M=$(systemctl list-units --all --no-legend --plain 'ark-map@*' | awk '{print $1}' | sed -n 's/^ark-map@\\(.*\\)\\.service$/\\1/p' | grep -ix -- "$NAME" | head -1)
  if [ -z "$M" ]; then
    echo "no testmap or live map called '$NAME'. Testmaps: $(python3 -c "import json; print(' '.join(sorted(json.load(open('$REG')).get('maps',{}))))" 2>/dev/null); maps: $(systemctl list-units --all --no-legend --plain 'ark-map@*' | awk '{print $1}' | sed 's/^ark-map@//; s/\\.service$//' | tr '\\n' ' ')" >&2
    exit 2
  fi
  UNIT="ark-map@$M.service"; LOG="/srv/ark/server/ShooterGame/Saved/Logs/$M.log"
fi
echo "[vps logs] $UNIT \${SCOPE:-(system journal)}" >&2
`;
  if (o.gameLog) {
    return `${resolveUnit}[ -n "$LOG" ] && [ -f "$LOG" ] || { echo "no game log for $NAME ($LOG)" >&2; exit 2; }
echo "[vps logs] $LOG" >&2
${o.until ? `timeout ${o.timeoutS} tail -n0 -F "$LOG" | grep -m1 -E -- ${shQuote(o.until)}` : `tail -n ${o.lines} "$LOG"${grep}`}`;
  }
  if (o.until) {
    return `${resolveUnit}set +e
timeout ${o.timeoutS} journalctl $SCOPE -u "$UNIT" -f -n0 -o short-iso --no-pager | grep -m1 -E -- ${shQuote(o.until)}
rc=\${PIPESTATUS[1]}
[ "$rc" = 0 ] || echo "[vps logs] no line matched within ${o.timeoutS} s" >&2
exit $rc`;
  }
  const standby = o.standby
    ? ` | awk -v main="$(systemctl $SCOPE show -p MainPID --value "$UNIT")" '{ if (match($0, /\\[[0-9]+\\]:/)) { pid = substr($0, RSTART + 1, RLENGTH - 3); if (pid != main) print } }'`
    : "";
  // A filter searches a wide window and keeps the last N matches, not the matches among the last N lines.
  const window = o.grep || o.standby ? 50000 : o.lines;
  return `${resolveUnit}journalctl $SCOPE -u "$UNIT"${since} -n ${window} -o short-iso --no-pager${standby}${grep}${window !== o.lines ? ` | tail -n ${o.lines}` : ""}`;
}

/** `openark vps logs <map|testmap|panel> ...` */
export async function cmdLogs(args: string[]): Promise<number> {
  const o = parseLogsArgs(args);
  if (typeof o === "string") {
    console.error(o);
    return 2;
  }
  if (!/^[A-Za-z0-9_-]{1,40}$/.test(o.target)) {
    console.error(`vps logs: '${o.target}' is not a map or testmap name`);
    return 2;
  }
  const r = await sshRun(logsScript(o));
  return r.status ?? 1;
}
