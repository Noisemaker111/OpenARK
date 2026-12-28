import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { features } from "./score.ts";

const { scenes } = JSON.parse(readFileSync(join(import.meta.dir, "recordings", "stock_ark_client.json"), "utf8"));
const matched = (said: Parameters<typeof features>[0]) => features(said, scenes).filter((f) => f.pass).map((f) => f.id);

test("a client that says nothing matches nothing", () => {
  expect(features({}, scenes).length).toBeGreaterThan(0);
  expect(matched({})).toEqual([]);
  expect(matched({ day_cycle: { noon_12: {}, dusk_20: {} }, biomes_poses: { fov_vert_rad: {}, cameras: {} } })).toEqual([]);
});

test("stock's own numbers match, and the hours are not mixed up", () => {
  const noon = { sun_elev_sin: 0.8683, dir_intensity: 30, bloom_intensity: 2.33 };
  expect(matched({ day_cycle: { noon_12: noon } })).toEqual(["sky.sun_height_at_12", "sky.sun_brightness_at_12", "sky.bloom_at_12"]);
  expect(matched({ day_cycle: { dusk_20: noon } })).not.toContain("sky.sun_height_at_20");
  expect(matched({ day_cycle: { noon_12: { ...noon, sun_elev_sin: 0.86 } } })).not.toContain("sky.sun_height_at_12");
});

test("a look the wrong way up is no match", () => {
  const look = (dir: number[]) => matched({ biomes_poses: { cameras: { footpaw_beach: { dir } } } });
  expect(look([0.8191520443, 0, -0.5735764364])).toEqual(["camera.look_footpaw_beach"]);
  expect(look([0.8191520443, 0, 0.5735764364])).toEqual([]);
  expect(look([0.8191520443, 0])).toEqual([]);
});
