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
  planLegs,
  planLines,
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
    expect(lines.filter((l) => l.startsWith("  [")).length).toBe(3);
  });
  test("a server-only reload skips the client leg; nothing changed says so", () => {
    expect(planLines({ client: "a", server: "a" }, "b", [], [teleport])).toContain("would run: openark dev --no-client --server all (in a clean tree at b, as openark reload)");
    expect(planLines({ client: "a", server: "a" }, "b", [], [])[1]).toContain("nothing to reload");
  });
  test("the card keeps the last max lines and says how many it dropped", () => {
    const many = Array.from({ length: 8 }, (_, i) => ({ ...chat, sha: `${i}`.repeat(40), body: `Users see: change ${i}.\n` }));
    const lines = planLines({ server: "a" }, "b", [], many);
    expect(lines).toContain("card: 8 line(s); it shows 6");
    expect(lines.at(-1)).toBe("  [server] livemods: Change 7");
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
