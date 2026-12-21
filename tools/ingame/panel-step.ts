// `openark ingame panel`: the panel lane proven on the test host (ARK_SSH_HOST). Builds this checkout's `ark` (the panel,
// its API and the embedded website) with `vps build ark-panel`, starts `ark serve` from a scratch config (no maps, its own
// port, its own ark_dir under /tmp) inside a sandbox where `systemctl --user` reaches no bus, so the boot-survival sync can
// enable or disable nothing on the host, then reads the API's /api/auth/info (what `vps panel`'s health check reads) and the
// website's index and app.js. Writes target/bench/<stamp>-ingame-panel/{panel.txt,auth.json} as captures.
import { spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { shQuote, SSH_HOST, sshRun } from "../../ark-render/tools/lib/ssh.ts";
import { defaultWorkspace } from "../../ark-render/tools/vps/build.ts";
import { liveHosts, resolveHost } from "./proof.ts";

const root = resolve(import.meta.dir, "../..");

/** The remote script: scratch config, sandboxed serve, three reads, stop. Prints PANEL_* lines the probe asserts on. */
export function panelScript(bin: string): string {
  return `set -uo pipefail
BIN=${shQuote(bin)}
D=$(mktemp -d /tmp/ingame-panel.XXXXXX)
trap 'kill $SERVE 2>/dev/null; rm -rf "$D"' EXIT
PORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
echo "PANEL_BIN $(sha256sum "$BIN" | cut -c1-16) $(stat -c %y "$BIN" | cut -c1-19)"
ARK_CONFIG="$D/panel.json" "$BIN" init "$D/ark" ingame.invalid >/dev/null 2>&1 || { echo "PANEL_INIT_FAILED"; exit 1; }
python3 - "$D/panel.json" "$PORT" <<'PY'
import json, sys
p = sys.argv[1]; c = json.load(open(p))
c["listen"] = "127.0.0.1:" + sys.argv[2]; c["maps"] = []
json.dump(c, open(p, "w"), indent=2)
PY
mkdir -p "$D/run"
# No user bus: every user-unit call serve's boot-survival sync makes fails, so it changes no unit on this host.
env -u DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR="$D/run" DBUS_SESSION_BUS_ADDRESS="unix:path=$D/run/none" ARK_CONFIG="$D/panel.json" "$BIN" serve > "$D/serve.log" 2>&1 &
SERVE=$!
ok=0
if watch-run wait --http "http://127.0.0.1:$PORT/api/auth/info" --stall 30 --quiet && curl -fsS -m 5 "http://127.0.0.1:$PORT/api/auth/info" -o "$D/auth.json"; then ok=1; fi
if [ "$ok" = 1 ]; then echo "PANEL_AUTH_INFO $(head -c 400 "$D/auth.json")"; else echo "PANEL_AUTH_INFO_FAILED"; fi
curl -sS -m 5 -o "$D/index.html" -w 'PANEL_INDEX http=%{http_code} bytes=%{size_download}\\n' "http://127.0.0.1:$PORT/" || echo "PANEL_INDEX_FAILED"
curl -sS -m 5 -o /dev/null -w 'PANEL_APPJS http=%{http_code} bytes=%{size_download}\\n' "http://127.0.0.1:$PORT/assets/app.js" || echo "PANEL_APPJS_FAILED"
echo "PANEL_TITLE $(grep -o '<title>[^<]*</title>' "$D/index.html" | head -1)"
echo "--- serve.log (last 30 lines)"; tail -30 "$D/serve.log"
[ "$ok" = 1 ]
`;
}

export async function panelStep(_args: string[]): Promise<number> {
  const live = liveHosts();
  if (live.includes(SSH_HOST) || live.includes(resolveHost(SSH_HOST))) {
    console.error(`refusing: ARK_SSH_HOST=${SSH_HOST} is the live game host`);
    return 2;
  }
  const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
  const out = join(root, "target", "bench", `${stamp}-ingame-panel`);
  mkdirSync(out, { recursive: true });
  console.log(`[ingame panel] building this checkout's ark panel on ${SSH_HOST}`);
  const b = spawnSync(process.execPath, [join(root, "tools", "openark.ts"), "vps", "build", "ark-panel", "--fast"], { cwd: root, stdio: "inherit", env: process.env });
  if (b.status !== 0) {
    console.log(`[ingame panel] build failed (exit ${b.status})`);
    return 1;
  }
  const bin = `${defaultWorkspace()}/target/fast/ark`;
  const r = await sshRun(`bash -c ${shQuote(panelScript(bin))}`, { capture: true });
  const text = `${r.stdout}${r.stderr}`;
  process.stdout.write(text);
  writeFileSync(join(out, "panel.txt"), text);
  const auth = text.match(/^PANEL_AUTH_INFO (.*)$/m)?.[1];
  if (auth) writeFileSync(join(out, "auth.json"), `${auth}\n`);
  const code = r.status ?? 1;
  console.log(`[ingame panel] ${code === 0 ? "passed" : `FAILED (exit ${code})`}`);
  return code;
}
