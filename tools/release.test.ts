// A release against a server and a GitHub made of variables: what is live after it worked, and after each part failed.
import { describe, expect, test } from "bun:test";
import { type BoxSays, type Offer, offersFor, release, takeBack, type World } from "./release.ts";

const start = (): Offer[] => [
  { tag: "v0.1.28", hidden: true, newest: false },
  { tag: "payload-v0.1.28", hidden: true, newest: false },
  { tag: "v0.1.27", hidden: true, newest: false },
  { tag: "payload-v0.1.27", hidden: true, newest: false },
  { tag: "server", hidden: false, newest: false },
  { tag: "payload-v0.1.26", hidden: false, newest: true },
  { tag: "v0.1.20", hidden: false, newest: false },
];

interface Broken { refuses?: boolean; silent?: boolean; edit?: string; stale?: boolean; crashes?: boolean; noWayBack?: boolean }
function world(broken: Broken = {}, live = "before", offers = start()) {
  let box: BoxSays = { live: { version: live } };
  let gone = 0;
  let asked = 0;
  const w: World & { offersNow: () => Offer[]; live: () => string; asks: string[] } = {
    asks: [],
    offersNow: () => offers,
    live: () => box.live!.version!,
    async server() {
      if (broken.silent && asked) throw new Error("no answer");
      if (broken.crashes && gone > 40_000) box = { live: { version: live }, refused: { version: "v0.1.28", why: "the map crashed" } };
      return structuredClone(box);
    },
    async giveServer(version, back) {
      asked++;
      w.asks.push(`${version}${back ? " back" : ""}`);
      if (back && broken.noWayBack) throw new Error("GitHub is down");
      if (back) box = { live: { version: live } };
      else if (broken.refuses) box = { live: { version: live }, refused: { version, why: "hatch stayed 40" } };
      else box = { live: { version, left: "" } };
    },
    offers: async () => structuredClone(offers),
    async setOffer(o) {
      if (broken.edit === o.tag && !o.hidden) throw new Error("GitHub said no");
      offers = offers.map((x) => (x.tag === o.tag ? { ...o } : o.newest ? { ...x, newest: false } : x));
    },
    async playersGet() {
      const at = offers.find((o) => o.newest && !o.hidden)?.tag ?? "";
      return broken.stale ? { files: "v0.1.26", app: "v0.1.26" } : { files: at, app: at };
    },
    async wait(ms) {
      gone += ms;
    },
    say() {},
  };
  return w;
}
const shown = (w: { offersNow: () => Offer[] }) => w.offersNow().filter((o) => !o.hidden).map((o) => o.tag + (o.newest ? " (newest)" : ""));

describe("a release", () => {
  test("puts the server, the players' files and the app on one version", async () => {
    const w = world();
    await release("v0.1.28", w);
    expect(w.live()).toBe("v0.1.28");
    expect(shown(w)).toEqual(["v0.1.28 (newest)", "payload-v0.1.28", "server", "payload-v0.1.26", "v0.1.20"]);
  });

  test("a build the server does not hold never reaches a player", async () => {
    const w = world({ refuses: true });
    await expect(release("v0.1.28", w)).rejects.toThrow("hatch stayed 40. Everything is back as it was.");
    expect(w.asks).toEqual(["v0.1.28"]);
    expect(w.offersNow()).toEqual(start());
  });

  for (const [what, broken, why] of [
    ["the app cannot be shown", { edit: "v0.1.28" }, "GitHub said no"],
    ["the players' files cannot be shown", { edit: "payload-v0.1.28" }, "GitHub said no"],
    ["players still get the old ones", { stale: true }, "players do not get v0.1.28"],
  ] as [string, Broken, string][]) {
    test(`everything goes back when ${what}, the server too`, async () => {
      const w = world(broken, "v0.1.27");
      await expect(release("v0.1.28", w)).rejects.toThrow(`${why}`);
      expect(w.live()).toBe("v0.1.27");
      expect(w.asks).toEqual(["v0.1.28", "v0.1.28 back"]);
      expect(w.offersNow()).toEqual(start());
    });
  }

  test("says so when something could not go back", async () => {
    await expect(release("v0.1.28", world({ stale: true, noWayBack: true }))).rejects.toThrow("NOT everything went back: the server: GitHub is down");
  });

  test("changes nothing without a server that takes releases, or with half a build", async () => {
    const none = { ...world(), server: async () => null };
    await expect(release("v0.1.28", none)).rejects.toThrow("Nothing changed");
    const half = world({}, "before", start().filter((o) => o.tag !== "v0.1.28"));
    await expect(release("v0.1.28", half)).rejects.toThrow("lacks the players' files or the app");
    expect(half.asks).toEqual([]);
  });

  test("the first one can be taken back after it worked, to what players had, and released again", async () => {
    const w = world();
    await release("v0.1.28", w);
    expect(await takeBack(w)).toBe("v0.1.26");
    expect(w.live()).toBe("before");
    expect(w.offersNow()).toEqual(start());
    await expect(takeBack(w)).rejects.toThrow("no release to take back");
    await release("v0.1.28", w);
    expect(w.live()).toBe("v0.1.28");
  });

  test("a later one goes back to the release before it", async () => {
    const w = world({}, "v0.1.27", offersFor("v0.1.27", start()).concat(start().filter((o) => !/27$/.test(o.tag)).map((o) => ({ ...o, newest: false }))));
    await release("v0.1.28", w);
    expect(await takeBack(w)).toBe("v0.1.27");
    expect(shown(w).filter((t) => /2[78]/.test(t))).toEqual(["v0.1.27 (newest)", "payload-v0.1.27"]);
  });

  test("an older one hides the newer from players", () => {
    const now = start().map((o) => (/0\.1\.28$/.test(o.tag) ? { ...o, hidden: false, newest: o.tag === "v0.1.28" } : o));
    expect(offersFor("v0.1.27", now)).toEqual([
      { tag: "v0.1.28", hidden: true, newest: false },
      { tag: "payload-v0.1.28", hidden: true, newest: false },
      { tag: "v0.1.27", hidden: false, newest: true },
      { tag: "payload-v0.1.27", hidden: false, newest: false },
    ]);
  });
});
