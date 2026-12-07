#!/usr/bin/env bun
// Send a bench script to an active PC warm client (`Step::Serve`), stream its diag events live, and fail fast if the client stops ticking.
import { existsSync, readFileSync, renameSync, statSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";

const ARK_DIR = process.env.ARK_DIR || "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK";
const PC_BIN = join(ARK_DIR, "ShooterGame", "Binaries", "Win64");
const STATUS_PATH = join(PC_BIN, "ark-bench-status.json");
const REQ_PATH = join(PC_BIN, "ark-bench-req.txt");
const RES_PATH = join(PC_BIN, "ark-bench-res.json");
const DIAG_PATH = join(PC_BIN, "ark-render-diag.jsonl");

const args = process.argv.slice(2);
if (args.length === 0) {
  console.error("Usage: bun tools/bench/warm-exec.ts <script-file|-> [--quiet-after <secs>]");
  process.exit(1);
}

const scriptArg = args[0];
let quietAfter = 60;
const qi = args.indexOf("--quiet-after");
if (qi >= 0 && qi + 1 < args.length) quietAfter = Number(args[qi + 1]) || 60;

const body = scriptArg === "-" ? readFileSync(0, "utf8") : readFileSync(resolve(scriptArg), "utf8");

if (!existsSync(STATUS_PATH)) {
  console.error(`[warm-exec] no warm client status at ${STATUS_PATH}`);
  process.exit(1);
}
const st0 = JSON.parse(readFileSync(STATUS_PATH, "utf8"));
const age0 = Math.floor(Date.now() / 1000) - (st0.unix_s || 0);
if (!st0.serving || !st0.connected || !st0.in_body || age0 > 20) {
  console.error(`[warm-exec] warm client not ready: ${JSON.stringify(st0)} (age ${age0}s)`);
  process.exit(1);
}

let diagOffset = existsSync(DIAG_PATH) ? statSync(DIAG_PATH).size : 0;
const id = `exec-${process.pid}-${Date.now()}`;
const tmp = `${REQ_PATH}.tmp`;
writeFileSync(tmp, `#id=${id}\n${body.replace(/\r\n/g, "\n")}\n`);
renameSync(tmp, REQ_PATH);
console.log(`[warm-exec] sent request ${id} (${body.trim().split("\n").length} lines)`);

let lastEventAt = Date.now();
const interesting = new Set([
  "bench",
  "weapon_state",
  "weapon_stuck",
  "weapon_stuck_recovered",
  "weapon_stuck_timeout",
  "shoot_reload_round",
  "shoot_reload_result",
  "attack_round",
  "attack_result",
  "failed",
  "net_failure",
  "travel_failure",
]);

function drainDiag() {
  if (!existsSync(DIAG_PATH)) return;
  const size = statSync(DIAG_PATH).size;
  if (size <= diagOffset) return;
  const buf = readFileSync(DIAG_PATH);
  const chunk = buf.subarray(diagOffset, size).toString("utf8");
  diagOffset = size;
  for (const line of chunk.split("\n")) {
    const t = line.trim();
    if (!t) continue;
    lastEventAt = Date.now();
    try {
      const ev = JSON.parse(t);
      if (interesting.has(ev.kind)) {
        console.log(`[${ev.kind}] ${ev.msg ?? ""}`);
      }
    } catch {}
  }
}

while (true) {
  drainDiag();
  if (existsSync(RES_PATH)) {
    try {
      const res = JSON.parse(readFileSync(RES_PATH, "utf8"));
      if (res.id === id) {
        drainDiag();
        console.log(`[warm-exec] done ok=${res.ok} ms=${res.ms} ticks=${res.ticks}${res.error ? ` error=${res.error}` : ""}`);
        process.exit(res.ok ? 0 : 1);
      }
    } catch {}
  }
  if (existsSync(STATUS_PATH)) {
    try {
      const st = JSON.parse(readFileSync(STATUS_PATH, "utf8"));
      const age = Math.floor(Date.now() / 1000) - (st.unix_s || 0);
      if (age > 25 && Date.now() - lastEventAt > 25_000) {
        console.error(`[warm-exec] warm client stopped updating status (age ${age}s)`);
        process.exit(1);
      }
    } catch {}
  }
  if (Date.now() - lastEventAt > quietAfter * 1000) {
    console.error(`[warm-exec] no diag events for ${quietAfter}s`);
    process.exit(1);
  }
  Bun.sleepSync(50);
}
