// `vps events` / `vps dino`: rows from the three files, one UTC clock, and the filters.
import { describe, expect, test } from "bun:test";
import { eventsScript, filterEvents, formatRow, parseLines, parseWhen, utcDays } from "./events.ts";

const NOW = Date.parse("2026-12-14T19:00:00Z");
const LINES = [
  'analytics\t{"t":1797246226575,"k":"tame","p":"Jon","c":"Rex","l":145}',
  'analytics\t{"t":1797248855852,"k":"pos","p":"Jon","x":1,"y":2,"z":3,"l":78,"ride":""}',
  'analytics\t{"t":1797248401601,"k":"kill","p":"Sismeel","v":"Dodo","l":75,"wild":true,"w":"Pike","x":1,"y":2,"z":3}',
  'hitreg\t{"t":1797246503.938,"by":"Sismeel","verdict":"server_counted","class":"Therizino_Character_BP_C","bone":"Hip","range_cm":4396}',
  'witness\t{"t":1797274109979,"kind":"destroy","ids":"268099852:436659655","class":"Scorpion_Character_BP_C","name":"Sugarplum Pulmonoscorpius","level":180,"x":1,"y":2,"z":3,"cause":"destroyed-by: script"}',
  "garbage line",
  'witness\t{"broken',
].join("\n");

describe("vps events", () => {
  test("parses every source into UTC rows, sorted by time, skipping junk", () => {
    const rows = parseLines(LINES);
    expect(rows.map((r) => r.kind)).toEqual(["tame", "hit", "kill", "pos", "destroy"]);
    expect(rows[0]!.at).toBe("2026-12-14T11:03:46Z");
    expect(rows[0]!.what).toBe("Rex lvl 145");
    expect(rows[1]!.ms).toBe(1797246503938);
    expect(rows[4]!.ids).toBe("268099852:436659655");
    expect(formatRow(rows[0]!)).toContain("tame       Jon");
  });

  test("filters: time window, noisy kinds hidden unless asked, player, dino by ids or text", () => {
    const rows = parseLines(LINES);
    const all = { from: 0, to: NOW };
    expect(filterEvents(rows, all).map((r) => r.kind)).not.toContain("pos");
    expect(filterEvents(rows, { ...all, kinds: new Set(["pos"]) })).toHaveLength(1);
    expect(filterEvents(rows, { ...all, who: "sism" }).map((r) => r.kind)).toEqual(["hit", "kill"]);
    expect(filterEvents(rows, { ...all, dino: "268099852:436659655" })).toHaveLength(1);
    expect(filterEvents(rows, { ...all, dino: "therizino" }).map((r) => r.kind)).toEqual(["hit"]);
    expect(filterEvents(rows, { from: Date.parse("2026-12-14T12:00:00Z"), to: NOW }).map((r) => r.kind)).toEqual(["destroy"]);
  });

  test("times: relative, ISO taken as UTC, unix seconds; days cover the window", () => {
    expect(parseWhen("1h", NOW)).toBe(NOW - 3_600_000);
    expect(parseWhen("2d", NOW)).toBe(NOW - 172_800_000);
    expect(parseWhen("2026-12-14T18:00", NOW)).toBe(Date.parse("2026-12-14T18:00:00Z"));
    expect(parseWhen("1797246226", NOW)).toBe(1797246226000);
    expect(() => parseWhen("yesterday", NOW)).toThrow("not a time");
    expect(utcDays(Date.parse("2026-12-13T23:30:00Z"), NOW)).toEqual(["2026-12-13", "2026-12-14"]);
  });

  test("host script reads only the asked days, maps or testmaps, and sanitizes the name", () => {
    const s = eventsScript("TheIsland;rm -rf /", ["2026-12-14"]);
    expect(s).toContain("/srv/ark/maps/'TheIslandrm-rf'");
    expect(s).toContain("/srv/ark/testmaps/");
    expect(s).toContain("analytics/2026-12-14.jsonl");
    expect(s).not.toContain("2026-12-13");
  });
});
