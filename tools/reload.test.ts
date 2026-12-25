import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  CARD_LINES,
  WHAT_MAX,
  auditViolations,
  clientCompileGate,
  notice,
  queueFrom,
  queueItems,
  startPoints,
  unknownCommand,
  batchWait,
  commitStatus,
  featureOf,
  noticeItems,
  otherPlayers,
  parseGateLog,
  parsePlayers,
  pendingUse,
  planLegs,
  planLines,
  sidesOf,
  useSignals,
  whatsNew,
  type Commit,
  type ReloadEvent,
  cardShown,
  cardWaiting,
  pinProblem,
  rowLands,
} from "./reload.ts";

const teleport: Commit = {
  sha: "0bd79390aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  subject: "map: right-click a tribe tame on the full map to teleport it to you",
  body: "map: right-click ...\n\nUsers see: Right-click a tame's pin on the full map and pick Teleport to me. It lands next to you.\nIn-game: server: tamesummon .* teleported\n",
  files: ["ark-render/crates/ark-render/src/map/ui.rs", "ark-render/crates/livemods/src/map_social/tames.rs"],
};

describe("openark reload: what changed", () => {
  test("sides come from the files a commit touches", () => {
    expect(sidesOf(teleport.files)).toEqual(["client", "server"]);
    expect(sidesOf(["ark-render/crates/arkfix/src/save.rs"])).toEqual(["server"]);
    expect(sidesOf(["ark-render/crates/ark-render/src/wheel/mod.rs"])).toEqual(["client"]);
    // Tooling and docs never reload the game.
    expect(sidesOf(["tools/dev.ts", "AGENTS.md", "games/evolved/ark-server/src/lib.rs"])).toEqual([]);
  });

  test("the notice says the commit's Users see line, else its subject without the prefix", () => {
    expect(whatsNew(teleport)).toBe("Right-click a tame's pin on the full map and pick Teleport to me");
    expect(whatsNew({ subject: "fix(wheel): draw slice labels over the virtual-cursor dot", body: "" })).toBe("Draw slice labels over the virtual-cursor dot");
    expect(whatsNew({ subject: "x".repeat(200), body: "" }).length).toBeLessThanOrEqual(WHAT_MAX);
    // A prefix naming two features ("pings, wheel:") goes too.
    expect(whatsNew({ subject: "pings, wheel: one middle click drops the quick waypoint", body: "" })).toBe("One middle click drops the quick waypoint");
  });

  test("feature comes from the subject prefix, else the changed module", () => {
    expect(featureOf(teleport)).toBe("map");
    expect(featureOf({ subject: "fix(wheel): labels", files: [] })).toBe("wheel");
    expect(featureOf({ subject: "Draw labels", files: ["ark-render/crates/ark-render/src/pings/mod.rs"] })).toBe("pings");
  });

  test("In-game trailers name the log line that shows real use", () => {
    expect(useSignals(teleport.body)).toEqual([{ side: "server", re: "tamesummon .* teleported" }]);
    expect(useSignals("In-game: client: wheel: chose (\n")).toEqual([]); // a bad regex is ignored, not thrown
  });

  test("notice items: one per commit, game and maps merged, the worse state of the two", () => {
    expect(noticeItems([teleport], { client: "live", server: "failed" }).map((i) => `${i.side}:${i.feature}:${i.state}`)).toEqual(["both:map:failed"]);
    expect(noticeItems([teleport], { client: "live", server: "waiting" }).map((i) => i.state)).toEqual(["waiting"]);
    expect(noticeItems([teleport], { client: "live", server: undefined }).map((i) => i.side)).toEqual(["client"]);
  });
});

describe("openark reload: one at a time, batched", () => {
  test("waits until the last landing on origin/main has been quiet", () => {
    expect(batchWait(100_000, 130_000, 60)).toContain("waiting 60 s");
    expect(batchWait(100_000, 161_000, 60)).toBeNull();
    expect(batchWait(null, 0, 60)).toBeNull();
  });

  test("players besides Jon (by game folder) hold the server leg back", () => {
    const out = [
      "The Island (2)",
      "  Jon                      76561198090749127  v0.1.20      c:/program files (x86)/steam/steamapps/common/ARK (Stream)/ShooterGame/Binaries/Win64",
      "  Friend                   76561198000000001  v0.1.19",
      "Ragnarok (0)",
    ].join("\n");
    const players = parsePlayers(out);
    expect(players.map((p) => `${p.map}/${p.name}`)).toEqual(["The Island/Jon", "The Island/Friend"]);
    const others = otherPlayers(players, "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK (Stream)\\ShooterGame\\Binaries\\Win64");
    expect(others.map((p) => p.name)).toEqual(["Friend"]);
  });
});

describe("openark reload: events against the commit", () => {
  const live: ReloadEvent = { event: "live", run: "r1", sha: teleport.sha, subject: teleport.subject, side: "server", at: "2026-12-21T03:00:00.000Z", signals: useSignals(teleport.body) };
  test("a live commit with a use signal is watched until it is used", () => {
    const now = Date.parse("2026-12-21T03:10:00Z");
    expect(pendingUse([live], now, 24 * 3600_000).map((p) => p.sha)).toEqual([teleport.sha]);
    const used: ReloadEvent = { event: "used", run: "r1", sha: teleport.sha, side: "server", at: "2026-12-21T03:05:00.000Z", line: "livemods: tamesummon 123 teleported" };
    expect(pendingUse([live, used], now, 24 * 3600_000)).toEqual([]);
    const s = commitStatus([live, used], teleport.sha.slice(0, 8));
    expect(s.reloads[0]!.event).toBe("live");
    expect(s.used[0]!.line).toContain("teleported");
  });

  test("errors seen after a reload are recorded against every commit it put live", () => {
    const err: ReloadEvent = { event: "error", run: "r1", side: "server", at: "2026-12-21T03:01:00.000Z", line: "Fatal error!", shas: [teleport.sha] };
    expect(commitStatus([live, err], teleport.sha).errors.length).toBe(1);
  });
});

describe("openark reload audit: reloads outside the pipeline", () => {
  test("a dev build staged into Jon's game or a dev promote after the cutover is a violation", () => {
    const cutoverMs = Date.parse("2026-12-21T04:00:00Z");
    const v = auditViolations({
      cutoverMs,
      manifests: [
        { file: "payload-v1020.manifest.json", note: "dev ddde4138+dirty", mtimeMs: cutoverMs + 1000 },
        { file: "payload-v1021.manifest.json", note: "land 0bd79390aa", mtimeMs: cutoverMs + 2000 },
        { file: "payload-v1019.manifest.json", note: "dev 1234567", mtimeMs: cutoverMs - 1000 },
      ],
      promotes: parseGateLog(
        [
          "20261221-050011  dev:95d7d613 TheIsland      fda14665ba3a canary_ok              promote livemods /srv/x/liblivemods.so (saved world (1 on, 819ms))",
          "20261221-050111  land:0bd79390aa TheIsland      fda14665ba3a saved_and_applied      promote livemods /srv/x/liblivemods.so (saved world)",
          "20261221-030011  dev:95d7d613 TheIsland      fda14665ba3a canary_ok              promote livemods /srv/x/liblivemods.so (before cutover)",
          "20261221-050211  openark server (PC) TheIsland      1395d801467d saved_and_applied      apply live settings (saved)",
        ].join("\n"),
      ),
    });
    expect(v.length).toBe(2);
    expect(v[0]).toContain("dev ddde4138+dirty");
    expect(v[1]).toContain("dev:95d7d613");
  });
});

// Jon, Dec 21: "no stop doing this the idea of the project is seamless for all users this is core feature".
// A reload goes live with any number of players on; holding it because of who is online is a bug.
describe("openark reload: never held because players are online", () => {
  const jon = "c:/program files (x86)/steam/steamapps/common/ARK (Stream)/ShooterGame/Binaries/Win64";
  const crowd = parsePlayers(["The Island (3)", `  Jon                      76561198090749127  v0.1.20      ${jon}`, "  Friend                   76561198000000001  v0.1.19", "Ragnarok (1)", "  Stranger                 76561198000000002  v0.1.18"].join("\n"));
  test("the server leg runs with other players on every map", () => {
    const plan = planLegs(0, 2, crowd, jon);
    expect(plan.server).toBe(true);
    expect(plan.held).toBeUndefined();
  });
  test("an unreadable player list does not hold it either", () => {
    expect(planLegs(1, 1, "openark server players failed: timeout", jon)).toEqual({ client: true, server: true });
  });
  test("no code in the reload path decides to skip a target by who is online", () => {
    const { readFileSync } = require("node:fs") as typeof import("node:fs");
    const { join } = require("node:path") as typeof import("node:path");
    const root = join(import.meta.dir, "..");
    for (const f of ["tools/reload.ts", "tools/dev.ts", "ark-render/tools/vps/live.ts"]) {
      const src = readFileSync(join(root, f), "utf8");
      expect({ f, hit: /otherPlayers\([^)]*\)\s*;?\s*\n?\s*if|players besides Jon|anyone besides Jon|stop and ask Jon/i.test(src) }).toEqual({ f, hit: false });
    }
  });
});

describe("openark reload --plan", () => {
  const chat: Commit = { sha: "5ca5ce86bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", subject: "openark chat: steer the server from in-game chat", body: "Users see: Type ai <request> in global chat.\n", files: ["ark-render/crates/livemods/src/chat.rs"] };
  test("lists each side's commits with their card text and the dev legs it would run", () => {
    const lines = planLines({ client: "aaaaaaaaaaaa", server: "aaaaaaaaaaaa" }, "2e6b1afde55b", [teleport], [teleport, chat]);
    expect(lines).toContain("would run: openark dev --server all (in a clean tree at 2e6b1afde5, as openark reload)");
    expect(lines).toContain("client: 1 commit(s) since aaaaaaaaaa");
    expect(lines).toContain("server: 2 commit(s) since aaaaaaaaaa");
    expect(lines).toContain("  5ca5ce86bb livemods: Type ai <request> in global chat");
    expect(lines.filter((l) => l.startsWith("  [")).length).toBe(2);
  });
  test("a server-only reload skips the client leg; nothing changed says so", () => {
    expect(planLines({ client: "a", server: "a" }, "b", [], [teleport])).toContain("would run: openark dev --no-client --server all (in a clean tree at b, as openark reload)");
    expect(planLines({ client: "a", server: "a" }, "b", [], [])[1]).toContain("nothing to reload");
  });
  test("the card shows six lines and says how many more changed", () => {
    const many = Array.from({ length: 8 }, (_, i) => ({ ...chat, subject: `feat${i}: x`, sha: `${i}`.repeat(40), body: `Users see: change ${i}.\n` }));
    const lines = planLines({ server: "a" }, "b", [], many);
    expect(lines).toContain('card: 8 line(s); it shows the 6 that matter most to players, then "+2 more"');
    expect(lines.at(-1)).toBe("  [server] Change 7");
    const n = notice("r1", "t", many, { client: undefined, server: "live" });
    expect(n.items).toHaveLength(CARD_LINES);
    expect(n.more).toBe(2);
  });
});

describe("openark reload: the card says what players see", () => {
  const c = (sha: string, body: string, subject = "livemods: x"): Commit => ({ sha: sha.repeat(40).slice(0, 40), subject, body, files: ["ark-render/crates/livemods/src/a.rs"] });
  test("a Users see line that wraps is read whole", () => {
    expect(whatsNew(c("1", "Users see: the card shows the bow icons with\nshots left from its torpor. More.\n\nCo-Authored-By: x"))).toBe("The card shows the bow icons with shots left from its torpor");
    expect(whatsNew(c("1", "Users see: one line.\nIn-game: server: x\n"))).toBe("One line");
  });
  test("a commit players see nothing of has no line, and plumbing never pushes a feature off", () => {
    const feature = c("a", "Users see: Up arrow opens a phone.\n");
    const nothing = c("b", "Users see: nothing; a hot swap no longer fails.\n");
    const plumbing = Array.from({ length: 7 }, (_, i) => c(`${i}`, "", `arkfix: log thing ${i}`));
    const items = noticeItems([feature, nothing, ...plumbing], { client: undefined, server: "live" });
    expect(items).toHaveLength(6);
    expect(items[0]!.what).toBe("Up arrow opens a phone");
    expect(items.some((i) => i.what.startsWith("Nothing"))).toBe(false);
    expect(items.at(-1)!.what).toBe("Log thing 6");
  });
});

describe("openark reload: the card picks what matters most to players", () => {
  // Dec 21's batch, as it landed: the phone and a fix to it, two player features known only by subject, four features
  // written for players (one of them on both sides) and plumbing on both sides.
  const C = (sha: string, subject: string, body: string, files: string[]): Commit => ({ sha: sha.padEnd(40, "0"), subject, body, files });
  const ui = (f: string) => `ark-render/crates/ark-render/src/${f}`;
  const lm = (f: string) => `ark-render/crates/livemods/src/${f}`;
  const batch = [
    C("86cc9571", "Keep machine details out of the client: the cluster host comes from the build", "", ["ark-render/crates/ark-loader-abi/build.rs", ui("agent.rs")]),
    C("0469429d", "phone: up arrow opens a tame phone", "Users see: Up arrow opens a phone listing their tames; pick one and it lands beside them.\n", [ui("phone/mod.rs")]),
    C("fa9afae0", "phone: dark screen, readable text", "Users see: The phone's screen is dark with readable text.\n", [ui("phone/mod.rs")]),
    C("9585b803", "wheel: ammo wheel shows each type once and marks the one in the gun EQUIPPED", "", [ui("wheel/ammo.rs")]),
    C("a3d4e94e", "pings, wheel: one middle click drops the quick waypoint; only a 350 ms hold opens the wheel", "", [ui("map/mod.rs"), ui("wheel/hold.rs")]),
    C("e639de41", "ark-ui + openark mod: render OpenARK's UI to PNG", "", ["ark-render/crates/ark-render/Cargo.toml", ui("hud/ark_ui.rs"), ui("wheel/game.rs")]),
    C("4973e999", "pings: KO card icons", "Users see: The card beside a pinged wild dino shows shots left.\n", [ui("pings.rs")]),
    C("450aa934", "lib: shrink gate", "Users see: A Shrink Gate engram at level 75.\n", [ui("shrink_gate.rs"), lm("shrink_gate/mod.rs")]),
    C("66bde8f6", "loadfix: connect the stream client off the game thread", "", [ui("loadfix/stream_file.rs")]),
    C("2198a1f8", "livemods: tame calls need power", "Users see: Calling a tame needs a powered Generator or Tek Transmitter.\n", [lm("tame_call/mod.rs")]),
    C("1d3136cb", "crafting: craft from a box", "Users see: craft X makes every craft they asked for.\n", [lm("crafting/mod.rs")]),
    C("d5be8a32", "arkfix: log game-thread frame gaps around hot swaps", "", ["ark-render/crates/arkfix/src/swap.rs"]),
    C("1187ff63", "arkfix: hot swap race", "Users see: nothing; a server hot swap no longer fails spuriously.\n", ["ark-render/crates/arkfix/src/swap.rs"]),
  ];
  const items = noticeItems(batch, { client: "live", server: "live" });
  test("six lines: new features first, then a player feature known by subject; never plumbing or a fix to a new feature", () => {
    expect(items.map((i) => i.sha)).toEqual(["0469429d", "a3d4e94e", "4973e999", "450aa934", "2198a1f8", "1d3136cb"]);
  });
  test("a commit on both sides is one line", () => {
    expect(items.filter((i) => i.sha === "450aa934").map((i) => i.side)).toEqual(["both"]);
  });
  test("with room, the fix and the plumbing come back in landing order", () => {
    const all = noticeItems(batch, { client: "live", server: "live" }, Infinity);
    expect(all.map((i) => i.sha)).toEqual(batch.filter((c) => !c.sha.startsWith("1187ff63")).map((c) => c.sha.slice(0, 8)));
  });
});

describe("openark reload: the Windows client compile gates the client leg", () => {
  const proof = { key: "k", sha: "a".repeat(40), ok: true as const, at: "t", host: "runner", ms: 4000, target: "x86_64-pc-windows-msvc", crates: ["ark-render"] };
  test("a client leg with a proof of its exact client tree goes", () => {
    expect(clientCompileGate(true, { ok: true, proof, how: "proven at aaaaaaaaaa on runner" }).go).toBe(true);
  });
  test("a client leg whose tree never compiled, or failed, is refused", () => {
    expect(clientCompileGate(true, { ok: false, why: "the client tree at bbbbbbbbbb has not passed the Windows client compile anywhere" })).toEqual({
      go: false,
      line: "reload REFUSED: the client tree at bbbbbbbbbb has not passed the Windows client compile anywhere",
    });
    expect(clientCompileGate(true, null).go).toBe(false);
  });
  test("a server-only reload needs no client compile", () => {
    expect(clientCompileGate(false, null).go).toBe(true);
  });
});

describe("reload --at pins one landed commit", () => {
  test("no pin is fine; a pin must name a landed commit", () => {
    const sha = "c".repeat(40);
    expect(pinProblem(undefined, null, false)).toBeNull();
    expect(pinProblem("", null, false)).toContain("needs a commit");
    expect(pinProblem("--dry-run", null, false)).toContain("needs a commit");
    expect(pinProblem("abc1234", null, false)).toContain("no such commit");
    // A worktree's own commit, not on origin/main: reload ships only landed code.
    expect(pinProblem("abc1234", sha, false)).toContain("not on origin/main");
    expect(pinProblem("abc1234", sha, true)).toBeNull();
  });
});

describe("reload watch captures the card in the real game", () => {
  test("the payload's show line names the notice id", () => {
    // hud/reload_card.rs: crate::log(&format!("reload card: showing {id} ({} line(s), +{} more)", ...))
    expect(cardShown("[12:00:01] reload card: showing 2026-12-21T18-45-25-851Z (6 line(s), +16 more)")).toBe("2026-12-21T18-45-25-851Z");
    expect(cardShown("reload card: nothing")).toBeNull();
  });
  test("a staged card not yet seen keeps the watcher up; a seen one does not", () => {
    const n = JSON.stringify({ id: "r1", items: [{ what: "x", state: "live" }] });
    expect(cardWaiting(n, null)).toBe("r1");
    expect(cardWaiting(n, "r0\n")).toBe("r1");
    expect(cardWaiting(n, "r1\n")).toBeNull();
    expect(cardWaiting(null, null)).toBeNull();
    expect(cardWaiting("{not json", null)).toBeNull();
  });
});

describe("a client staged with ARK closed counts as landed", () => {
  test("staged for next launch lands; restart-needed in a running game and failures do not", () => {
    expect(rowLands({ state: "live", reason: "swapped in 1864 ms" })).toBe(true);
    // tools/dev.ts, no running game for the target:
    expect(rowLands({ state: "restart-needed", reason: "ARK not running here: v0.1.20 loads at next launch" })).toBe(true);
    expect(rowLands({ state: "restart-needed", reason: "running loader has no live swap watcher (close ARK, run 'openark dev --loader')" })).toBe(false);
    expect(rowLands({ state: "restart-needed", reason: "swapped; but startup-only hooks need a restart" })).toBe(false);
    expect(rowLands({ state: "failed", reason: "ARK not running here: v0.1.20 loads at next launch" })).toBe(false);
  });
});

describe("openark reload: a landing queues the reload, and a closed game never blocks a land (ask 21)", () => {
  const spec = JSON.parse(readFileSync(join(import.meta.dir, "..", "door.json"), "utf8")) as Record<string, { run: string; on?: string }[]>;
  test("door queues the reload after landing, on this PC, and no door stage looks at the game or reloads it", () => {
    expect(spec.after!.filter((e) => e.on === "pc").map((e) => e.run)).toContain("bun tools/reload.ts queue");
    const stages = [...spec.lint!, ...spec.typecheck!, ...(spec.tests ?? [])].map((e) => e.run).join("\n");
    expect(stages).not.toMatch(/reload|presence|ShooterGame|dev\.ts|hot-?swap|server players/i);
  });
  const server: Commit = { sha: "5e".repeat(20), subject: "shrink: gate", body: "", files: ["ark-render/crates/livemods/src/shrink_gate.rs"] };
  const tools: Commit = { sha: "70".repeat(20), subject: "door: faster", body: "", files: ["tools/check.ts"] };
  test("queues each game or map commit once per side, skips tooling, and never queues a side twice", () => {
    expect(queueItems([teleport, server, tools], []).map((i) => `${i.sha.slice(0, 4)}:${i.side}`)).toEqual(["0bd7:client", "0bd7:server", "5e5e:server"]);
    const queued: ReloadEvent[] = [{ event: "queued", run: "q", sha: teleport.sha, subject: teleport.subject, side: "client", at: "t" }];
    expect(queueItems([teleport], queued).map((i) => i.side)).toEqual(["server"]);
  });
  test("a queue run starts at its last mark, else the side's last reload, and never at a sha a rewrite dropped", () => {
    const st = { client: { sha: "c1", at: "t" }, server: { sha: "s1", at: "t" } };
    const all = () => true;
    expect(queueFrom("client", "m1", st, all)).toBe("m1");
    expect(queueFrom("server", undefined, st, all)).toBe("s1");
    expect(queueFrom("client", "gone", st, (s) => s !== "gone")).toBe("c1");
    expect(queueFrom("server", undefined, {}, all)).toBeNull();
  });
  test("--at <sha> ships exactly the last reload..pin: the queue never moves a reload's start, and what landed after the pin stays queued", () => {
    const pin = "9a".repeat(20);
    const after: Commit = { ...server, sha: "af".repeat(20), subject: "shrink: after the pin" };
    // Queued by their landings before Jon's pinned reload ran.
    const ev: ReloadEvent[] = [
      { event: "queued", run: "q1", sha: server.sha, subject: server.subject, side: "server", at: "t1" },
      { event: "queued", run: "q2", sha: after.sha, subject: after.subject, side: "server", at: "t2" },
    ];
    const st = { client: { sha: "c0", at: "t0" }, server: { sha: "s0", at: "t0" } };
    // Start is the side's last reload (or --since), whatever the queue holds: the pinned range is s0..pin, nothing earlier.
    expect(startPoints(undefined, st)).toEqual({ client: "c0", server: "s0" });
    expect(startPoints("b4", st)).toEqual({ client: "b4", server: "b4" });
    // The pinned reload put `server` live and moved the server side to the pin; `after` is past the pin and stays queued.
    const ran: ReloadEvent[] = [...ev, { event: "live", run: "r", sha: server.sha, subject: server.subject, side: "server", at: "t3" }];
    const moved = { ...st, server: { sha: pin, at: "t3" } };
    expect(startPoints(undefined, moved).server).toBe(pin);
    expect(commitStatus(ran, after.sha).reloads.map((r) => r.event)).toEqual(["queued"]);
    expect(commitStatus(ran, server.sha).reloads.map((r) => r.event)).toEqual(["queued", "live"]);
    // The next queue run neither re-queues the pinned commit nor queues `after` twice.
    expect(queueItems([server, after], ran)).toEqual([]);
  });
  test("an unknown subcommand (a typo, or one an older copy predates) is refused, never run as a reload", () => {
    expect(unknownCommand(["qeueu"])).toContain("unknown command qeueu");
    for (const ok of [[], ["--at", "abc"], ["--since", "abc", "--dry-run"], ["--plan"]]) expect(unknownCommand(ok)).toBeNull();
  });
});
