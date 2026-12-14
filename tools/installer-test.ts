#!/usr/bin/env bun
// Run every installer (OpenARK.exe) Rust test (lib, integration tests, bin) on this PC with visible
// progress. tools/check.ts runs the same suites as part of the one gate; this is the focused loop.
//
//   bun tools/installer-test.ts [filter] [--timeout 600]
//
// Every cargo line is echoed with elapsed seconds and saved to
// target/test-logs/<stamp>.log (shared repo-root target/). A heartbeat prints every 15 s while
// cargo is quiet, so a long compile never looks hung. On timeout or Ctrl+C the
// whole process tree is killed (taskkill /T), so nothing a test started is left
// behind. Leaves an already-open ARK alone, and fails if a new ShooterGame.exe
// appears during the run (a test must never launch the game).
import { mkdirSync, createWriteStream } from "node:fs";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dir, "..");
const installer = join(root, "installer");
const args = process.argv.slice(2);
let timeoutSec = 600;
const filters: string[] = [];
for (let i = 0; i < args.length; i++) {
  if (args[i] === "--timeout") timeoutSec = Number(args[++i]);
  else if (args[i] === "-h" || args[i] === "--help") {
    console.log("usage: bun tools/installer-test.ts [filter] [--timeout seconds]");
    process.exit(0);
  } else filters.push(args[i]!);
}
if (!Number.isFinite(timeoutSec) || timeoutSec <= 0) throw new Error("--timeout needs seconds > 0");

async function gamePids(): Promise<number[]> {
  if (process.platform !== "win32") return [];
  const p = Bun.spawn(["tasklist", "/FI", "IMAGENAME eq ShooterGame.exe", "/FO", "CSV", "/NH"], { stdout: "pipe" });
  const out = await new Response(p.stdout).text();
  return [...out.matchAll(/^"ShooterGame\.exe","(\d+)"/gm)].map((m) => Number(m[1]));
}

// The player's open ARK is left alone (Jon, 2026-12-13: tests run while the game is open);
// only a ShooterGame.exe that appears during the run is a test bug.
const before = await gamePids();
if (before.length) console.log(`ARK already running (pid ${before.join(", ")}); leaving it alone.`);

const logDir = join(root, "target", "test-logs");
mkdirSync(logDir, { recursive: true });
const stamp = new Date().toISOString().replace(/[:.]/g, "-");
const logPath = join(logDir, `${stamp}.log`);
const log = createWriteStream(logPath);
const t0 = Date.now();
const secs = () => ((Date.now() - t0) / 1000).toFixed(1).padStart(6);
const emit = (line: string) => {
  const s = `[${secs()}s] ${line}`;
  console.log(s);
  log.write(s + "\n");
};

const cargo = process.platform === "win32" ? "cargo.exe" : "cargo";
const cmd = [cargo, "test", "--profile", "fast", "--color", "never", ...filters];
emit(`$ ${cmd.join(" ")}  (cwd installer, timeout ${timeoutSec}s, log ${logPath})`);
const proc = Bun.spawn(cmd, { cwd: installer, stdout: "pipe", stderr: "pipe" });

let lastLine = "";
let lastAt = Date.now();
async function pump(stream: ReadableStream<Uint8Array>) {
  const decoder = new TextDecoder();
  let buf = "";
  for await (const chunk of stream) {
    buf += decoder.decode(chunk, { stream: true });
    let nl: number;
    while ((nl = buf.indexOf("\n")) >= 0) {
      const line = buf.slice(0, nl).replace(/\r$/, "");
      buf = buf.slice(nl + 1);
      if (!line.trim()) continue;
      lastLine = line.trim();
      lastAt = Date.now();
      emit(line);
    }
  }
  if (buf.trim()) emit(buf.trim());
}

function killTree(reason: string) {
  emit(`stopping: ${reason}`);
  if (process.platform === "win32") Bun.spawnSync(["taskkill", "/PID", String(proc.pid), "/T", "/F"]);
  else proc.kill("SIGKILL");
}

let killedFor: string | null = null;
const heartbeat = setInterval(() => {
  if (Date.now() - lastAt >= 15_000) emit(`... still running (last: ${lastLine.slice(0, 100) || "nothing yet"})`);
}, 15_000);
const deadline = setTimeout(() => {
  killedFor = `timeout after ${timeoutSec}s`;
  killTree(killedFor);
}, timeoutSec * 1000);
const onSignal = () => {
  killedFor = "interrupted";
  killTree(killedFor);
};
process.on("SIGINT", onSignal);
process.on("SIGTERM", onSignal);

// A test that launches the game is a bug: kill everything the moment it shows up.
const gameWatch = setInterval(async () => {
  const pids = (await gamePids()).filter((pid) => !before.includes(pid));
  if (pids.length && !killedFor) {
    killedFor = `ShooterGame.exe started during tests (pid ${pids.join(", ")})`;
    killTree(killedFor);
    for (const pid of pids) Bun.spawnSync(["taskkill", "/PID", String(pid), "/T", "/F"]);
  }
}, 1_000);

await Promise.all([pump(proc.stdout), pump(proc.stderr)]);
const code = await proc.exited;
clearInterval(heartbeat);
clearInterval(gameWatch);
clearTimeout(deadline);
const result = killedFor ? `FAILED (${killedFor})` : code === 0 ? "passed" : `FAILED (cargo exit ${code})`;
emit(`${result} in ${secs().trim()}s. Log: ${logPath}`);
log.end();
process.exit(killedFor ? 1 : code);
