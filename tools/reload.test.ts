import { describe, expect, test } from "bun:test";
import {
  auditViolations,
  batchWait,
  commitStatus,
  featureOf,
  noticeItems,
  otherPlayers,
  parseGateLog,
  parsePlayers,
  pendingUse,
  legResult,
  planLegs,
  sidesOf,
  useSignals,
  whatsNew,
  type Commit,
  type ReloadEvent,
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
    expect(whatsNew({ subject: "x".repeat(200), body: "" }).length).toBeLessThanOrEqual(110);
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

  test("notice items: one per commit and side that changed, with its state", () => {
    const items = noticeItems([teleport], { client: "live", server: "failed" });
    expect(items.map((i) => `${i.side}:${i.feature}:${i.state}`)).toEqual(["client:map:live", "server:map:failed"]);
    expect(noticeItems([teleport], { client: "live", server: undefined }).map((i) => i.side)).toEqual(["client"]);
  });
});

describe("openark reload: one at a time, batched", () => {
  test("waits while a land runs and until the last land has been quiet", () => {
    expect(batchWait(true, null, 0, 60)).toContain("land is running");
    expect(batchWait(false, 100_000, 130_000, 60)).toContain("waiting 60 s");
    expect(batchWait(false, 100_000, 161_000, 60)).toBeNull();
    expect(batchWait(false, null, 0, 60)).toBeNull();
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
        { file: "payload-v1020.manifest.json", note: "dev b07fe441+dirty", mtimeMs: cutoverMs + 1000 },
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
    expect(v[0]).toContain("dev b07fe441+dirty");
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

// Ops relaying Jon, Dec 21: Jon's game being closed never blocks anything; the reload is queued for his next launch
// and the result is recorded (live, deferred, used).
describe("openark reload with Jon's game closed", () => {
  const closed = { target: "client tiny", state: "restart-needed", reason: "ARK not running here: v0.1.21 loads at next launch" };
  test("the client leg is deferred, not failed: the build is staged for his next launch and the side moves on", () => {
    const r = legResult("client", [closed], 0, "log");
    expect(r.event).toBe("deferred");
    expect(r.done).toBe(true);
    expect(r.why).toContain("loads at his next launch");
  });
  test("live stays live; any other restart-needed or a missing row still fails and is retried", () => {
    expect(legResult("client", [{ target: "client tiny", state: "live", reason: "swapped" }], 0, "log")).toMatchObject({ event: "live", done: true });
    expect(legResult("client", [{ ...closed, reason: "running loader has no live swap watcher" }], 0, "log")).toMatchObject({ event: "failed", done: false });
    expect(legResult("client", [], 1, "log")).toMatchObject({ event: "failed", done: false });
    expect(legResult("server", [{ target: "server TheIsland", state: "restart-needed", reason: "ARK not running here" }], 0, "log").event).toBe("failed");
  });
});
