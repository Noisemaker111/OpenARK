import { afterAll, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { mergedServerFile, privateParts, pull, SERVER_FILE } from "./server-file.ts";

const dir = mkdtempSync(join(tmpdir(), "server-file-"));
afterAll(() => rmSync(dir, { recursive: true, force: true }));

test("the repo's file says eggs hatch at 120x and holds nothing private", () => {
  const doc = JSON.parse(readFileSync(SERVER_FILE, "utf8"));
  expect(doc.settings["Game.ini|/script/shootergame.shootergamemode|EggHatchSpeedMultiplier"]).toBe("120.0");
  expect(doc.run).toEqual(["TheIsland"]);
  expect(privateParts(doc)).toEqual([]);
  expect(privateParts({ settings: { "a|b|SpectatorPassword": "x" }, game: { admin_password: "y", rcon_port: 1 } })).toHaveLength(3);
});

// The box holds the same cases (blood/panel/panel_tests.blood, "the server file").
const base = { a: "1", b: "1", gone: "1", s: { x: "1", y: "1" }, mods: ["1"] };
const box = { a: "2", b: "3", gone: "1", new: "box", s: { x: "5", y: "1" }, mods: ["1", "2"] };
const repo = { a: "1", b: "4", s: { x: "1", y: "9" }, mods: ["1"] };
const merged = { a: "2", b: "4", s: { x: "5", y: "9" }, mods: ["1", "2"], new: "box" };

test("an edit on the website and one in the repo both survive; the repo wins where both changed one value", () => {
  expect(mergedServerFile(base, box, repo)).toEqual(merged);
  expect(mergedServerFile(base, base, base)).toEqual(base);
});

test("GitHub takes the website's edits, and refuses a private value", async () => {
  let answer: unknown = { base, file: box };
  const site = Bun.serve({ port: 0, fetch: () => Response.json(answer) });
  try {
    const url = `http://localhost:${site.port}`;
    const file = join(dir, "server.json");
    writeFileSync(file, JSON.stringify(repo));
    expect(await pull(url, file)).toBe(true);
    expect(JSON.parse(readFileSync(file, "utf8"))).toEqual(merged);
    expect(await pull(url, file)).toBe(false);
    answer = { base: null, file: box };
    expect(await pull(url, file)).toBe(false);
    answer = { base, file: { ...box, game: { server_password: "x" } } };
    expect(pull(url, file)).rejects.toThrow("private");
  } finally {
    site.stop(true);
  }
});
