import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { features } from "./score.ts";

const { scenes } = JSON.parse(readFileSync(join(import.meta.dir, "recordings", "stock_ark_client.json"), "utf8"));
const matched = (said: Parameters<typeof features>[0]) => features(said, scenes).filter((f) => f.pass).map((f) => f.id);

test("a client that says nothing matches nothing", () => {
  expect(features({}, scenes).length).toBeGreaterThan(0);
  expect(matched({})).toEqual([]);
  expect(matched({ places: { underwater: {}, snow: {} }, biomes_poses: { fov_vert_rad: {}, cameras: {} } })).toEqual([]);
});

/** A client that says of every place exactly what stock did. */
const stock = () => ({
  places: Object.fromEntries(scenes.map(({ name, cbuffers: c }: any) => [name, {
    sun_dir: [c.sun_dir_ue[0], c.sun_dir_ue[2], c.sun_dir_ue[1]], sun_rgb: c.sun_radiance_rgb, sky_light: [...c.sky_sh_r, ...c.sky_sh_g, ...c.sky_sh_b],
    saturation: c.tonemap_sat, vignette: c.tonemap_vignette, bloom: c.tonemap_bloom_rgb[0], exposure: c.tonemap_exposure, film: c.tonemap_film_cm0_cd2_cm1_ch3, film_slope: c.tonemap_film_cm2,
  }])),
}) as any;
const places = (ids: string[]) => ids.filter((id) => !id.startsWith("camera."));

test("stock's own numbers match at every place", () => {
  expect(places(matched(stock()))).toEqual(places(features({}, scenes).map((f) => f.id)));
});

test("a place, an hour or a number mixed up is no match", () => {
  const said = stock();
  [said.places.underwater, said.places.jungle] = [said.places.jungle, said.places.underwater];
  expect(matched(said)).not.toContain("film.saturation_underwater");
  expect(matched(said)).not.toContain("film.vignette_jungle");
  const late = stock();
  late.places["home-night"].sun_dir = late.places.snow.sun_dir;
  late.places["home-night"].sky_light = late.places.snow.sky_light;
  late.places.snow.film_slope += 0.01;
  for (const id of ["sky.sun_direction_at_23.5", "sky.sky_light_at_23.5", "film.curve_snow"]) expect(matched(late)).not.toContain(id);
});

test("a look the wrong way up is no match", () => {
  const look = (dir: number[]) => matched({ biomes_poses: { cameras: { footpaw_beach: { dir } } } });
  expect(look([0.8191520443, 0, -0.5735764364])).toEqual(["camera.look_footpaw_beach"]);
  expect(look([0.8191520443, 0, 0.5735764364])).toEqual([]);
  expect(look([0.8191520443, 0])).toEqual([]);
});
