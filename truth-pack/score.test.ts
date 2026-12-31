import { expect, test } from "bun:test";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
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

test("answer changes reuse the built client binary and do not require pkg fetch", () => {
  const tmp = mkdtempSync(join(tmpdir(), "client-binary-cache-"));
  try {
    const bin = join(tmp, "bin");
    const home = join(tmp, "home");
    const log = join(tmp, "blood.log");
    mkdirSync(bin, { recursive: true });
    mkdirSync(home, { recursive: true });
    const realGit = Bun.which("git")!;
    writeFileSync(join(bin, "git"), `#!/bin/sh
for a in "$@"; do case "$a" in --work-tree=*) wt=\${a#--work-tree=};; esac; done
case "$*" in *read-tree*) mkdir -p "$wt/blood-ark-client"; : > "$wt/blood-ark-client/stock_cli.blood"; exit 0;; esac
exec "${realGit}" "$@"
`, { mode: 0o755 });
    writeFileSync(join(bin, "blood"), `#!/bin/sh
echo "$1" >> "${log}"
case "$1" in
  build)
    out=""
    while [ $# -gt 0 ]; do if [ "$1" = "-o" ]; then out=$2; shift 2; else shift; fi; done
    cat > "$out" <<'CLIENT'
#!/bin/sh
case "$1" in
  truth-probe) printf '%s' '{"places":{},"biomes_poses":{},"screens":{},"placed":{},"functions":""}' > "$2";;
  stock-answers) mkdir -p "$3"; : > "$3/ours.tsv";;
esac
exit 0
CLIENT
    chmod +x "$out"
    ;;
esac
exit 0
`, { mode: 0o755 });
    const child = join(tmp, "child.ts");
    writeFileSync(child, `import { ask } from ${JSON.stringify(join(import.meta.dir, "score.ts"))};
const tree = Bun.spawnSync(["git", "rev-parse", "HEAD^{tree}"], { cwd: ${JSON.stringify(join(import.meta.dir, ".."))} }).stdout.toString().trim();
const ark = "/tmp/fake-ark-0123456789abcdef";
const one = ask(tree, ark, "places", "screens", { "a.tsv": "# A\\tx\\ty\\nA\\ts\\t0\\t1\\n" });
const two = ask(tree, ark, "places", "screens", { "a.tsv": "# A\\tx\\ty\\nA\\ts\\t0\\t2\\n" });
console.log(JSON.stringify({ one, two }));
`);
    const res = Bun.spawnSync([process.execPath, child], {
      env: { ...process.env, HOME: home, PATH: `${bin}:${process.env.PATH}` },
      stdout: "pipe",
      stderr: "pipe",
    });
    expect(res.exitCode, res.stderr.toString()).toBe(0);
    expect(JSON.parse(res.stdout.toString())).toEqual({
      one: { places: {}, biomes_poses: {}, screens: {}, placed: {}, functions: "" },
      two: { places: {}, biomes_poses: {}, screens: {}, placed: {}, functions: "" },
    });
    expect(readFileSync(log, "utf8").trim().split("\n")).toEqual(["build"]);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
});

/** A checkout with no recordings, answers or game files, and tools that only record that they were run. */
function cliSandbox() {
  const tmp = mkdtempSync(join(tmpdir(), "client-score-cli-"));
  const repo = join(tmp, "repo");
  const dir = join(repo, "truth-pack");
  const bin = join(tmp, "bin");
  const home = join(tmp, "home");
  const log = join(tmp, "tools.log");
  mkdirSync(dir, { recursive: true });
  mkdirSync(bin, { recursive: true });
  mkdirSync(home, { recursive: true });
  for (const f of ["score.ts", "functions.ts", "screens.ts"]) writeFileSync(join(dir, f), readFileSync(join(import.meta.dir, f)));
  for (const tool of ["git", "blood", "rustc", "compute", "cargo"]) {
    writeFileSync(join(bin, tool), `#!/bin/sh\necho "${tool} $*" >> "${log}"\nexit 97\n`, { mode: 0o755 });
  }
  const run = (...args: string[]) => Bun.spawnSync([process.execPath, join(dir, "score.ts"), ...args], {
    cwd: repo,
    env: { ...process.env, HOME: home, PATH: bin },
    stdout: "pipe",
    stderr: "pipe",
  });
  return { tmp, home, log, run };
}

test("client score CLI handles help and rejects bad arguments before any data, cache or tool access", () => {
  const sandbox = cliSandbox();
  try {
    for (const args of [["--help"], ["-h"], ["--bogus", "--help"]]) {
      const help = sandbox.run(...args);
      expect(help.exitCode, help.stderr.toString()).toBe(0);
      expect(help.stdout.toString()).toContain("usage: bun truth-pack/score.ts [options]");
      expect(help.stdout.toString()).toContain("--base <commit>");
      expect(help.stderr.toString()).toBe("");
    }
    for (const [args, message] of [
      [["--bogus"], "unknown option: --bogus"],
      [["stray"], "unexpected argument: stray"],
      [["--base"], "--base needs a value"],
      [["--why", "--json"], "--why needs a value"],
    ] as const) {
      const bad = sandbox.run(...args);
      expect(bad.exitCode, bad.stderr.toString()).toBe(2);
      expect(bad.stderr.toString()).toContain(`truth-pack: ${message}`);
      expect(bad.stdout.toString()).toBe("");
    }
    expect(existsSync(sandbox.log)).toBe(false);
    expect(existsSync(join(sandbox.home, ".cache"))).toBe(false);
    expect(readdirSync(sandbox.home).filter((name) => name !== ".bun")).toEqual([]);
  } finally {
    rmSync(sandbox.tmp, { recursive: true, force: true });
  }
});
