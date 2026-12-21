// `openark ingame installer-join`: the friend-join fix proven on the test host (ARK_SSH_HOST), no human, no game
// on the PC, no live server. Builds this checkout's d3d11 loader + signed payload (`vps build dll` + sign-local,
// as `vps client` does) and cross-builds this checkout's OpenARK.exe on the host, then points it at a scratch
// Steam-shaped plain ARK (appmanifest_346110.acf over a symlink farm of the Wine game, no patch) under Wine:
// `status` must see a valid unpatched Steam game and no Tiny, `join`/`launch --no-launch` must choose the full
// game (never Tiny) and let the preflight install the patch there, and `status` after must be ready to join.
// Also runs the installer's Windows-only unit tests under Wine (Xvfb for the one window-creating test), and as a
// non-gating bonus boots the patched Wine client to the main menu. Captures land in target/bench/<stamp>-ingame-installer-join/.
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { shQuote, SSH_HOST, sshRun, TARGET_DIR } from "../../ark-render/tools/lib/ssh.ts";
import { buildWineTestRunnerSnippet, cargoEnv } from "../../ark-render/tools/vps/build.ts";
import { liveHosts, resolveHost } from "./proof.ts";
import { buildInstallerExe, fetchRunFile, INSTALLER_EXE, INSTALLER_WS, syncInstallerWorkspace } from "./installer-ws.ts";

const root = resolve(import.meta.dir, "../..");
const openark = join(root, "tools", "openark.ts");
/** The signed test payload version (`vps client` signs this checkout's build as v999.0.0). */
export const PAYLOAD_CODE = 999000000;
/** Remote run root on the test host; wiped at assembly and again after the captures are downloaded. */
export const RUN_ROOT = "/srv/ark/ingame-installer-join";

/** Windows path of a host path under Wine's Z: drive. */
export const winPath = (unix: string) => `Z:${unix.replace(/\//g, "\\")}`;

/** Phase 1: the scratch app (exe + payloads the preflight will stage from) and the Steam-shaped plain game. */
export function assembleScript(run: string): string {
  return `set -u
RUN=${shQuote(run)}
APP=$RUN/app
STEAM=$RUN/steam
GAME=$STEAM/steamapps/common/ARK
WIN64=$GAME/ShooterGame/Binaries/Win64
SRC=/srv/ark/winclient/game
rm -rf "$RUN"
mkdir -p "$APP/payloads/ase/ark-payload" "$RUN/out" "$RUN/home" "$WIN64" "$GAME/ShooterGame/Saved/Logs" "$GAME/ShooterGame/Saved/Config"
cp ${shQuote(INSTALLER_EXE)} "$APP/OpenARK.exe"
# payloads/ase/d3d11.dll arrives with the signed-payload upload below (the dll this run just built).
ln -s "$SRC/Engine" "$GAME/Engine"
ln -s "$SRC/ShooterGame/Content" "$GAME/ShooterGame/Content"
ln -s "$SRC/ShooterGame/Config" "$GAME/ShooterGame/Config"
for f in "$SRC"/ShooterGame/Binaries/Win64/*; do n=$(basename "$f"); case "$n" in d3d11.dll|ark-payload|ark-bench*|ark-render*|openark-*) continue;; esac; ln -s "$f" "$WIN64/$n"; done
for f in "$SRC"/ShooterGame/*; do n=$(basename "$f"); if [ ! -e "$GAME/ShooterGame/$n" ]; then ln -s "$f" "$GAME/ShooterGame/$n"; fi; done
mkdir -p "$RUN/prefix"
cp -al /srv/ark/winclient/prefix/drive_c "$RUN/prefix/drive_c" 2>/dev/null || cp -a /srv/ark/winclient/prefix/drive_c "$RUN/prefix/drive_c"
rm -rf "$RUN/prefix/drive_c/users"
cp -a /srv/ark/winclient/prefix/drive_c/users "$RUN/prefix/drive_c/users"
cp -a /srv/ark/winclient/prefix/dosdevices "$RUN/prefix/dosdevices"
for r in /srv/ark/winclient/prefix/*.reg; do cp -a "$r" "$RUN/prefix/"; done
cp -a /srv/ark/winclient/prefix/.update-timestamp "$RUN/prefix/" 2>/dev/null || true
find "$RUN/prefix/drive_c/users" -type d -name OpenARK -exec rm -rf {} + 2>/dev/null || true
echo "ASSEMBLED $RUN"
ls "$WIN64" | head -5`;
}

/** Phase 2: status/join/launch --no-launch/status under Wine against the scratch Steam install. */
export function wineRunScript(run: string): string {
  const steam = `${run}/steam`;
  return `set -u
RUN=${shQuote(run)}
APP=$RUN/app
STEAM=$RUN/steam
WIN64=$STEAM/steamapps/common/ARK/ShooterGame/Binaries/Win64
OUT=$RUN/out
printf '"AppState"\\n{\\n\\t"appid"\\t\\t"346110"\\n\\t"installdir"\\t\\t"ARK"\\n\\t"StateFlags"\\t\\t"4"\\n\\t"buildid"\\t\\t"1234567"\\n\\t"SizeOnDisk"\\t\\t"352400000000"\\n}\\n' > "$STEAM/steamapps/appmanifest_346110.acf"
ls -la "$WIN64" > "$OUT/win64-before.txt"
export WINEPREFIX="$RUN/prefix" WINEDEBUG=-all HOME="$RUN/home"
cd "$APP"
ZSTEAM=${shQuote(winPath(steam))}
run_wine() { name=$1; shift; timeout 300 wine OpenARK.exe "$@" --steam-root "$ZSTEAM" --json > "$OUT/$name.json" 2> "$OUT/$name.err"; echo "$name exit=$?"; }
run_wine status-before status
run_wine join-out join "The Island" --no-launch
run_wine launch-out launch --no-launch
run_wine status-after status
ls -la "$WIN64" > "$OUT/win64-after.txt"
for f in d3d11.dll ark-payload/payload-v${PAYLOAD_CODE}.dll ark-payload/payload-v${PAYLOAD_CODE}.manifest.json ark-payload/state.json ark-perf.json; do if [ -f "$WIN64/$f" ]; then echo "PATCH_FILE $f $(stat -c%s "$WIN64/$f")"; else echo "PATCH_FILE $f MISSING"; fi; done
wineserver -k 2>/dev/null || true
echo WINE_RUNS_DONE`;
}

/** Bonus (non-gating): boot the patched scratch game under Wine to the main menu, winclient-style. */
export function bonusMenuScript(run: string): string {
  return `set -u
RUN=${shQuote(run)}
WIN64=$RUN/steam/steamapps/common/ARK/ShooterGame/Binaries/Win64
OUT=$RUN/out
printf 'wait-menu\\nwait 5\\nquit\\n' > "$WIN64/ark-bench.txt"
rm -f "$WIN64/ark-render-diag.jsonl"
export WINEPREFIX="$RUN/prefix" WINEDEBUG=-all WINEDLLOVERRIDES=d3d11=n,b WINEFSYNC=1 HOME="$RUN/home"
QPORT=$(python3 -c 'import socket; s=socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
cd "$WIN64"
timeout 900 wine ShooterGame.exe -arkbench -arkoffpc -arkqport=$QPORT -nosplash -NoBattlEye -noepic -arkheadless -unattended -nosound -ResX=320 -ResY=180 -windowed -arknosample > "$OUT/menu-console.log" 2>&1 &
PID=$!
found=0; waited=0
while [ $waited -lt 780 ]; do
  if [ -f ark-render-diag.jsonl ] && grep -q bench_at_menu ark-render-diag.jsonl; then found=1; break; fi
  kill -0 $PID 2>/dev/null || break
  sleep 10; waited=$((waited+10))
done
for i in 1 2 3 4 5 6; do kill -0 $PID 2>/dev/null || break; sleep 10; done
kill $PID 2>/dev/null || true
wineserver -k 2>/dev/null || true
sleep 2
if [ -f ark-render-diag.jsonl ]; then tail -40 ark-render-diag.jsonl > "$OUT/bonus-diag.txt"; fi
LOG=$RUN/steam/steamapps/common/ARK/ShooterGame/Saved/Logs/ShooterGame.log
if [ -f "$LOG" ]; then tail -60 "$LOG" > "$OUT/bonus-shooterlog.txt"; fi
if [ "$found" = 1 ]; then echo "BONUS_MENU reached: the patched client reached the main menu (diag bench_at_menu, ~\${waited}s)"; else echo "BONUS_MENU not-reached after ~\${waited}s"; tail -5 "$OUT/bonus-diag.txt" 2>/dev/null || true; fi`;
}

/** The installer's Windows-only tests under Wine on the host. Xvfb gives one test a display to create its
 *  window on, and an explorer.exe in the test prefix's wineserver session backs the detach-fallback test
 *  (it parents through explorer.exe, which always exists on a real Windows desktop but a fresh Wine
 *  session may not have started yet — that flaked once, 2026-12-21). */
export function installerTestsScript(log: string): string {
  const env = cargoEnv({ triple: "x86_64-pc-windows-msvc", framePointers: false }, "fast", INSTALLER_WS);
  return `set -u
cd ${shQuote(INSTALLER_WS)}
export CARGO_TARGET_DIR=${shQuote(`${INSTALLER_WS}/target`)}
${buildWineTestRunnerSnippet()}
XVFB_PID=""
if command -v Xvfb >/dev/null 2>&1; then
  DISP=$(python3 -c 'import os; print(next(n for n in range(90, 200) if not os.path.exists(f"/tmp/.X11-unix/X{n}")))')
  Xvfb :$DISP -screen 0 1280x1024x24 >/dev/null 2>&1 &
  XVFB_PID=$!
  export DISPLAY=:$DISP
  sleep 2
  WINEPREFIX=$WINE_TEST_PREFIX WINEDEBUG=-all WINEDLLOVERRIDES=mscoree,mshtml= $WINE_BIN explorer.exe >/dev/null 2>&1 &
  sleep 3
fi
${env} nice -n 5 cargo test --profile fast --target x86_64-pc-windows-msvc --manifest-path installer/Cargo.toml -p ark-patcher --no-fail-fast > ${shQuote(log)} 2>&1
echo "TESTS_EXIT=$?"
grep -E "^test result" ${shQuote(log)} || true
if [ -n "$XVFB_PID" ]; then kill $XVFB_PID 2>/dev/null || true; fi`;
}

/** Sums cargo's `test result:` lines. */
export function parseTestResults(log: string): { passed: number; failed: number; ignored: number } {
  const out = { passed: 0, failed: 0, ignored: 0 };
  for (const m of log.matchAll(/test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored/g)) {
    out.passed += Number(m[1]);
    out.failed += Number(m[2]);
    out.ignored += Number(m[3]);
  }
  return out;
}

export interface JoinEvidence {
  before: Record<string, unknown> | null;
  joinOut: Record<string, unknown> | null;
  launchOut: Record<string, unknown> | null;
  after: Record<string, unknown> | null;
  patch: Record<string, number | null>;
}

/** The friend-join verdict from the four Wine JSONs plus the staged patch sizes. Pure, so it is unit-tested. */
export function evaluateJoin(ev: JoinEvidence): { ok: boolean; problems: string[]; lines: string[] } {
  const problems: string[] = [];
  const lines: string[] = [];
  const before = ev.before ?? {};
  const after = ev.after ?? {};
  const pv = (after.payload_versions ?? {}) as Record<string, unknown>;
  const tinyAfter = (after.tiny ?? {}) as Record<string, unknown>;
  if (before.game_dir_valid !== true) problems.push(`status-before: game_dir_valid=${String(before.game_dir_valid)} (the scratch Steam game was not seen as a valid ARK folder)`);
  if (before.perf_installed !== false) problems.push(`status-before: perf_installed=${String(before.perf_installed)} (the scratch game was not plain/unpatched)`);
  if ((before.tiny as Record<string, unknown> | undefined)?.installed) problems.push("status-before: Tiny already installed in the scratch (want a player with only the Steam game)");
  for (const [label, out] of [
    ["join", ev.joinOut],
    ["launch", ev.launchOut],
  ] as const) {
    if (out?.install !== "full") problems.push(`${label} --no-launch: install=${String(out?.install)} (want full; exe=${String(out?.exe ?? "?")})`);
    if (out?.no_launch !== true) problems.push(`${label} --no-launch: no_launch=${String(out?.no_launch)}`);
  }
  if (!problems.some((p) => p.includes("install="))) lines.push("installer-join: chose full Steam install (install=full)");
  const loader = ev.patch["d3d11.dll"];
  const payload = ev.patch[`ark-payload/payload-v${PAYLOAD_CODE}.dll`];
  if (!loader) problems.push("patch: Win64/d3d11.dll missing or empty after join/launch");
  if (!payload) problems.push(`patch: Win64/ark-payload/payload-v${PAYLOAD_CODE}.dll missing or empty after join/launch`);
  if (loader && payload) lines.push(`installer-join: patch in Win64: d3d11.dll ${loader} bytes, ark-payload/payload-v${PAYLOAD_CODE}.dll ${payload} bytes`);
  if (after.perf_installed !== true) problems.push(`status-after: perf_installed=${String(after.perf_installed)}`);
  if (after.ready_to_join !== true) problems.push(`status-after: ready_to_join=${String(after.ready_to_join)}`);
  if (pv.full !== pv.bundled || pv.bundled !== PAYLOAD_CODE) problems.push(`status-after: payload_versions full=${String(pv.full)} bundled=${String(pv.bundled)} (want both ${PAYLOAD_CODE})`);
  if (tinyAfter.installed !== false) problems.push(`status-after: tiny.installed=${String(tinyAfter.installed)} (Tiny must stay untouched)`);
  const warnings = after.integrity_warnings as unknown[] | undefined;
  if (warnings?.length) problems.push(`status-after: integrity_warnings=${warnings.join("; ")}`);
  if (!problems.length) lines.push(`installer-join: status after: perf_installed=true ready_to_join=true payload_full=${PAYLOAD_CODE} tiny_installed=false`);
  return { ok: problems.length === 0, problems, lines };
}

const parseJson = (s: string | null): Record<string, unknown> | null => {
  if (!s) return null;
  try {
    return JSON.parse(s) as Record<string, unknown>;
  } catch {
    return null;
  }
};

export async function installerJoinStep(_args: string[]): Promise<number> {
  const live = liveHosts();
  if (live.includes(SSH_HOST) || live.includes(resolveHost(SSH_HOST))) {
    console.error(`refusing: ARK_SSH_HOST=${SSH_HOST} is the live game host`);
    return 2;
  }
  const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
  const run = `${RUN_ROOT}/${stamp}`;
  const out = join(root, "target", "bench", `${stamp}-ingame-installer-join`);
  mkdirSync(out, { recursive: true });
  const t0 = Date.now();
  const say = (s: string) => console.log(`[ingame installer-join ${Math.round((Date.now() - t0) / 1000)}s] ${s}`);
  let code = 1;
  try {
    say(`building this checkout's client DLLs on ${SSH_HOST} (vps build dll), then signing the payload as v999.0.0`);
    const b = spawnSync(process.execPath, [openark, "vps", "build", "dll"], { cwd: root, stdio: "inherit", env: process.env });
    if (b.status !== 0) {
      say(`vps build dll failed (exit ${b.status})`);
      return 1;
    }
    const payloadDir = join(TARGET_DIR, "vps-client-payload");
    rmSync(payloadDir, { recursive: true, force: true });
    const dll = join(TARGET_DIR, "vps", "ark_payload.dll");
    if (!existsSync(dll)) {
      say(`no downloaded ark_payload.dll at ${dll} to sign`);
      return 1;
    }
    const s = spawnSync(process.execPath, [join(root, "ark-render", "tools", "publish-client-dll.ts"), "--sign-local", payloadDir, "--dll", dll, "--tag", "v999.0.0"], { cwd: join(root, "ark-render"), stdio: "inherit" });
    if (s.status !== 0) {
      say(`signing the payload failed (exit ${s.status})`);
      return 1;
    }
    if (!(await syncInstallerWorkspace(say))) return 1;
    const built = await buildInstallerExe(say);
    if (!built) return 1;
    say(`OpenARK.exe sha256 ${built.sha256.slice(0, 16)} (${built.size} bytes)`);
    console.log(`installer-join: exe sha256 ${built.sha256.slice(0, 16)} built on ${SSH_HOST} from this checkout`);

    const a1 = await sshRun(`bash -c ${shQuote(assembleScript(run))}`, { capture: true });
    process.stdout.write(`${a1.stdout}${String(a1.stderr ?? "")}`);
    if ((a1.status ?? 1) !== 0) {
      say("assembling the scratch Steam game failed");
      return 1;
    }
    const files = [`payload-v${PAYLOAD_CODE}.dll`, `payload-v${PAYLOAD_CODE}.manifest.json`, "state.json"];
    // The loader this run just built (downloaded by `vps build dll`) plus the signed payload, in the
    // payloads/ase layout the non-standalone exe searches beside itself (standalone extracts the same layout).
    const loaderLocal = join(TARGET_DIR, "vps", "d3d11.dll");
    if (!existsSync(loaderLocal)) {
      say(`no downloaded d3d11.dll at ${loaderLocal} from vps build dll`);
      return 1;
    }
    const t = spawnSync("tar", ["-c", "-C", payloadDir, ...files], { cwd: root, maxBuffer: 1 << 29 });
    if (t.status !== 0) {
      say(`tar of the signed payload failed (exit ${t.status})`);
      return 1;
    }
    const up = await sshRun(`tar -x -C ${shQuote(`${run}/app/payloads/ase/ark-payload`)}`, { input: t.stdout as Buffer });
    if ((up.status ?? 1) !== 0) {
      say("uploading the signed payload into the scratch app failed");
      return 1;
    }
    const upLoader = await sshRun(`cat > ${shQuote(`${run}/app/payloads/ase/d3d11.dll`)}`, { input: readFileSync(loaderLocal) });
    if ((upLoader.status ?? 1) !== 0) {
      say("uploading the loader into the scratch app failed");
      return 1;
    }

    const w = await sshRun(`bash -c ${shQuote(wineRunScript(run))}`, { capture: true });
    const wineText = `${w.stdout}${String(w.stderr ?? "")}`;
    process.stdout.write(wineText);
    writeFileSync(join(out, "wine-runs.txt"), wineText);
    const patch: Record<string, number | null> = {};
    for (const m of wineText.matchAll(/^PATCH_FILE (\S+) (\d+|MISSING)$/gm)) patch[m[1]!] = m[2] === "MISSING" ? null : Number(m[2]);

    const names = ["status-before", "join-out", "launch-out", "status-after", "win64-before.txt", "win64-after.txt"];
    const texts = new Map<string, string | null>();
    for (const n of names) {
      const text = await fetchRunFile(`${run}/out/${n}${n.endsWith(".txt") ? "" : ".json"}`);
      texts.set(n, text);
      if (text) writeFileSync(join(out, n.endsWith(".txt") ? n : `${n}.json`), text);
    }
    for (const n of ["status-before", "join-out", "launch-out", "status-after"]) {
      const err = await fetchRunFile(`${run}/out/${n}.err`);
      if (err) writeFileSync(join(out, `${n}.err.txt`), err);
    }
    const before = parseJson(texts.get("status-before") ?? null);
    const joinOut = parseJson(texts.get("join-out") ?? null);
    const launchOut = parseJson(texts.get("launch-out") ?? null);
    const after = parseJson(texts.get("status-after") ?? null);
    const verdict = evaluateJoin({ before, joinOut, launchOut, after, patch });
    for (const l of verdict.lines) console.log(l);
    if (!verdict.ok) {
      for (const p of verdict.problems) console.log(`installer-join: FAILED: ${p}`);
      console.log(`installer-join: join --no-launch said: ${JSON.stringify(joinOut)}`);
      console.log(`installer-join: status-after said: ${JSON.stringify(after)?.slice(0, 600)}`);
    }

    say("running the installer's Windows-only unit tests under Wine on the test host");
    const testsLogRemote = `${run}/out/installer-tests.log`;
    const tr = await sshRun(`bash -c ${shQuote(installerTestsScript(testsLogRemote))}`, { capture: true });
    const testsText = `${tr.stdout}${String(tr.stderr ?? "")}`;
    process.stdout.write(testsText.split("\n").filter((l) => l.startsWith("TESTS_EXIT") || l.startsWith("test result")).join("\n") + "\n");
    const testsLog = (await fetchRunFile(testsLogRemote)) ?? testsText;
    writeFileSync(join(out, "installer-tests.log"), testsLog);
    const sums = parseTestResults(testsLog);
    const testsOk = (tr.status ?? 1) === 0 && sums.failed === 0 && sums.passed > 0;
    console.log(`installer tests (Wine): ${sums.passed} passed, ${sums.failed} failed, ${sums.ignored} ignored${testsOk ? "" : " FAILED"}`);

    if (process.env.INGAME_INSTALLER_JOIN_SKIP_BONUS !== "1") {
      say("bonus: booting the patched scratch client to the main menu");
      const bm = await sshRun(`bash -c ${shQuote(bonusMenuScript(run))}`, { capture: true });
      const bonusText = `${bm.stdout}${String(bm.stderr ?? "")}`;
      process.stdout.write(bonusText);
      writeFileSync(join(out, "bonus.txt"), bonusText);
      for (const n of ["bonus-diag.txt", "bonus-shooterlog.txt", "menu-console.log"]) {
        const text = await fetchRunFile(`${run}/out/${n}`);
        if (text) writeFileSync(join(out, n), text);
      }
    } else {
      say("bonus skipped (INGAME_INSTALLER_JOIN_SKIP_BONUS=1)");
    }
    code = verdict.ok && testsOk ? 0 : 1;
    say(code === 0 ? "installer-join: passed" : "installer-join: FAILED");
    console.log(code === 0 ? "installer-join: passed" : "installer-join: FAILED");
    return code;
  } finally {
    await sshRun(`WINEPREFIX=${shQuote(`${run}/prefix`)} wineserver -k >/dev/null 2>&1 || true; rm -rf ${shQuote(run)}`, { capture: true }).catch(() => {});
  }
}
