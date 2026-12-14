// Scenario: a player whose game runs an old payload is told to update, and the server records it
// (Stage 93; Dec 14, Sismeel said `hello v18` on The Island and was never told anything).
// Two spawned player controllers answer the server's `arkmods ping` the way clients do
// (`ServerGlobalCommand "arkmods hello ..."`, the stock RPC the payload uses): "SimSkew" says
// `hello v18` (an old JonsPatch payload: no `mods=`, no `dir=`), "SimCurrent" says the wanted
// version. The testmap wants the latest release (`state/wanted-payload.txt`, the same override a
// map reads before the client feed). Checks, from the map's own `live-mods.json` and journal:
//   1. both versions are recorded, with SimCurrent's game folder;
//   2. SimSkew was told `payload v<wanted>` (its loader swaps live when it can), SimCurrent never;
//   3. still on v18 after the grace (livemods `sync::UPDATE_GRACE`, 45 s), SimSkew got exactly one
//      update notice (the stock HUD line every client shows) and SimCurrent none.
// Needs libmodharness.so on the testmap with this checkout's liblivemods.so chained behind it.
// Args: `-- --wanted <code>` (default: the newest `vX.Y.Z` tag's payload code).
import { spawnSync } from "node:child_process";
import { sshExec } from "../../../ark-render/tools/lib/ssh.ts";
import { versionCode } from "../../release-version.ts";
import type { ObjRef, SimClient } from "../rpc.ts";
import type { SimScenarioContext, SimScenarioResult } from "../runner.ts";

const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const GRACE_S = 45;
const CURRENT_DIR = "C:/Program Files (x86)/Steam/steamapps/common/ARK/ShooterGame/Binaries/Win64";

interface ClientRecord {
  name: string;
  status?: string;
  payload_version?: number;
  client_dir?: string;
  told_payload?: number;
  update_notice?: number;
}

function flag(args: string[], name: string): string | undefined {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
}

function latestTagCode(): number {
  const r = spawnSync("git", ["tag", "--list", "v*", "--sort=-v:refname"], { encoding: "utf8" });
  const tag = (r.stdout ?? "").split("\n").map((t) => t.trim()).find((t) => /^v\d+\.\d+\.\d+$/.test(t));
  if (!tag) throw new Error("no vX.Y.Z tag; pass -- --wanted <code>");
  return versionCode(tag);
}

function remote(cmd: string): string {
  const r = sshExec(cmd, { capture: true });
  if ((r.status ?? 1) !== 0) throw new Error(`${cmd}: ${String(r.stderr).trim()}`);
  return String(r.stdout);
}

async function spawnPlayer(ctx: SimScenarioContext, name: string, at: [number, number, number]): Promise<ObjRef & { actor: string }> {
  const c = ctx.client;
  const pc = await c.spawn(PC_CLASS, { location: at });
  ctx.cleanup(async () => void (await c.destroy(pc.actor)));
  const ps = await c.getProp<ObjRef | null>(pc.actor, "PlayerState");
  if (!ps?.ptr) throw new Error(`${name}: spawned controller has no PlayerState`);
  await c.setProp(ps.ptr, "PlayerName", name);
  return pc;
}

async function say(c: SimClient, pc: string, text: string) {
  await c.callUFunc(pc, "ServerGlobalCommand", [`arkmods ${text}`]);
}

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const c = ctx.client;
  if (!ctx.testmap) throw new Error("client-skew needs --testmap (it reads the map's state files)");
  const state = `/srv/ark/testmaps/${ctx.testmap}/state`;
  const wanted = Number(flag(ctx.args, "--wanted") ?? latestTagCode());
  const since = remote("date -u '+%Y-%m-%d %H:%M:%S'").trim();
  const records = (): Record<string, ClientRecord> => {
    const j = JSON.parse(remote(`cat ${state}/live-mods.json`)) as { players?: ClientRecord[] };
    return Object.fromEntries((j.players ?? []).map((p) => [p.name, p]));
  };

  await ctx.step("map_wants_the_latest_release", async () => {
    remote(`printf '%s\\n' ${wanted} > ${state}/wanted-payload.txt.tmp && mv ${state}/wanted-payload.txt.tmp ${state}/wanted-payload.txt`);
    await c.stepTicks({ seconds: 2 });
  });
  const old = await ctx.step("spawn_old_and_current_players", async () => {
    const old = await spawnPlayer(ctx, "SimSkew", [6000, -2000, 22_000]);
    const cur = await spawnPlayer(ctx, "SimCurrent", [6400, -2000, 22_000]);
    await c.stepTicks({ seconds: 3 }); // livemods' next pass sees them on and pings them
    return { old, cur };
  });
  const afterHello = await ctx.step("both_say_hello", async () => {
    await say(c, old.old.actor, "hello v18");
    await say(c, old.cur.actor, `hello v${wanted} mods= dir=${CURRENT_DIR}`);
    await c.stepTicks({ seconds: 2 });
    return records();
  });
  const t0 = performance.now();
  const afterGrace = await ctx.step("wait_out_the_update_grace", async () => {
    while ((performance.now() - t0) / 1000 < GRACE_S + 3) await c.stepTicks({ seconds: 2 });
    return records();
  });
  const journal = remote(`journalctl --user -u ark-test-${ctx.testmap} --since '${since}' --no-pager -o cat | grep -E 'Sim(Skew|Current)' || true`);
  const noticeLines = journal.split("\n").filter((l) => l.includes("update notice to"));
  const skew = afterGrace.SimSkew;
  const cur = afterGrace.SimCurrent;

  const checks = {
    oldVersionRecorded: afterHello.SimSkew?.payload_version === 18,
    currentVersionAndFolderRecorded: cur?.payload_version === wanted && cur?.client_dir === CURRENT_DIR,
    oldToldToUpdate: afterHello.SimSkew?.told_payload === wanted,
    currentNeverTold: cur?.told_payload === undefined && cur?.update_notice === undefined,
    noNoticeBeforeGrace: afterHello.SimSkew?.update_notice === undefined,
    oldNoticedAfterGrace: skew?.update_notice === wanted,
    exactlyOneNoticeLine: noticeLines.length === 1 && noticeLines[0]!.includes("SimSkew") && noticeLines[0]!.includes("old v18"),
  };
  console.error(`[client-skew] ${JSON.stringify({ wanted, afterHello, afterGrace, noticeLines })}`);
  return {
    name: "client-skew (an old payload's hello is recorded, told to update, and noticed once after the grace)",
    pass: Object.values(checks).every(Boolean),
    metrics: { wanted, checks, skew, current: cur, notice: noticeLines[0] ?? null, graceS: GRACE_S },
    notes: [journal.trim().split("\n").filter((l) => /says hello|update notice/.test(l)).join(" | ")],
  };
}
