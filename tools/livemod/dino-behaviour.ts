#!/usr/bin/env bun
// Watch every wild species on a testmap with a player beside it and regenerate the census's measured "wants players" verdicts.
/**
 *   bun tools/livemod/dino-behaviour.ts [--testmap census] [--only Class_C,Other_C] [--from table.tsv]
 *
 * The testmap must be up with this tree's livemods (`bun tools/vps.ts build livemods --fast
 * --testmap census`). The probe (crates/livemods/src/probe.rs) stands a player beside one
 * wild of each class, watches what its AI does on its own (targets you, swings at you,
 * runs off), then asks the game's own GetTargetingDesire/FindTarget. Writes the full table
 * to target/dino-behaviour.tsv and each class's "wants a nearby player" verdict to
 * crates/livemods/src/dino_player_desire.tsv, which the census compiles in (the desire is
 * the game's own answer, Blueprint overrides included; a live map can't be asked it).
 * --from re-reads a saved table instead of running the probe.
 */
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { shQuote, sshExec } from "../lib/ssh.ts";

const REPO = resolve(import.meta.dir, "../..");
const args = process.argv.slice(2);
const opt = (name: string) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
};
const testmap = opt("--testmap") ?? "census";
const only = (opt("--only") ?? "").split(",").filter(Boolean);
const from = opt("--from");
const state = `/srv/ark/testmaps/${testmap}/state`;
const unit = `ark-test-${testmap}.service`;

// Follow the map's log from before the request; the wait ends on the probe's last line
// or on systemd's line for the process exiting, never on a clock.
const run = from ? { status: 0, stdout: readFileSync(from, "utf8"), stderr: "" } : sshExec(
  [
    `systemctl --user is-active -q ${shQuote(unit)} || { echo "testmap ${testmap} is not running" >&2; exit 2; }`,
    `journalctl --user -u ${shQuote(unit)} -f -n0 --no-pager | grep -a --line-buffered -E "probe:|Main process exited" | tee /dev/stderr | grep -a -m1 -qE "probe: (finished|no wild|failed)|Main process exited" &`,
    `printf '%s\\n' ${only.map(shQuote).join(" ")} > ${shQuote(state + "/dino-probe.req")}`,
    `wait $!`,
    `kill %1 2>/dev/null`,
    `systemctl --user is-active -q ${shQuote(unit)} || { echo "testmap ${testmap} stopped during the probe" >&2; exit 3; }`,
    `cat ${shQuote(state + "/dino-probe.tsv")}`,
  ].join("\n"),
  { capture: true },
);
process.stderr.write(run.stderr ?? "");
if (run.status !== 0) process.exit(run.status ?? 1);

const rows = (run.stdout as string).trim().split("\n");
const head = rows[0].split("\t");
const col = (r: string[], name: string) => r[head.indexOf(name)];
mkdirSync(join(REPO, "target"), { recursive: true });
writeFileSync(join(REPO, "target", "dino-behaviour.tsv"), rows.join("\n") + "\n");

const verdicts = new Map<string, string>();
for (const line of rows.slice(1)) {
  const r = line.split("\t");
  if (col(r, "n") === "0") continue;
  const wants = Number(col(r, "desire")) > 0 || col(r, "find_hit") === "1" || col(r, "locked_after_s") !== "-";
  verdicts.set(col(r, "class"), wants ? "wants_players" : "ignores_players");
}
if (only.length === 0) {
  const out = [...verdicts].sort(([a], [b]) => a.localeCompare(b)).map(([c, v]) => `${c}\t${v}`);
  writeFileSync(join(REPO, "crates/livemods/src/dino_player_desire.tsv"), out.join("\n") + "\n");
  console.log(`wrote ${out.length} measured verdicts to crates/livemods/src/dino_player_desire.tsv`);
}
console.log(`full table: target/dino-behaviour.tsv (${rows.length - 1} classes)`);
