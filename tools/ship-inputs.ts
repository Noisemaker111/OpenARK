// What each player-facing ship is built from: the paths whose change means players or servers get an update.
// Read from the sources (Cargo path deps, `include_bytes!`, the Blood a build.rs builds, the built-in mod list), never kept by hand: the hand-kept lists
// missed the Blood panel and the built-in mods, so `ship` called a finished mod "not player-facing" (#246, Dec 26).
// Tools, docs and tests alone are in none of them, so they make no build.
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join, posix } from "node:path";
import { builtinModDirs, MANIFEST_FILE, parseManifest } from "./mod-infra.ts";
import { PAYLOAD_MODS } from "./payload-mods.ts";

/** Baked map pictures the website serves to the in-game map (docs/map.md). */
export const MAP_PICTURES = "ark-render/maps-art";

/** The desktop app, and the native client it downloads and knows by hash. */
const APP_INPUTS = ["openark-blood-ui", "blood-ark-client", "blood-ark-bpvm", "blood-ark-core", "blood-ark-frame"];

/** The pure-Blood dedicated server (`openark-server` built from `bin/blood-ark-server`). */
export const SERVER_BLOOD_INPUTS = [
  "bin/blood-ark-server",
  "blood-ark-server",
  "blood-ark-core",
  "blood-ark-bpvm",
  "blood-ark-frame",
  "blood-ark-client/mod-host",
];
/** The server libraries `vps live` hot-swaps (live.ts SERVER_LIBS) and the binaries of the website. */
const SERVER_CRATES = ["ark-render/crates/arkfix", "ark-render/crates/livemods"];
const PANEL_CRATES = ["ark-render/crates/panel", "ark-render/crates/arkswarm"];
/** The signed payload (ark_payload.dll) and its loader (d3d11.dll). */
const PAYLOAD_CRATES = ["ark-render/crates/ark-render", "ark-render/crates/ark-loader"];
const RUST_WORKSPACE = ["ark-render/Cargo.toml", "ark-render/Cargo.lock", "rust-toolchain.toml"];
/** The website and API the box runs (`openark-panel`). */
export const PANEL_BLOOD_INPUTS = ["blood/panel"];
/** `ark-restore`, which `ark restore` runs on the box. */
export const RESTORE_BLOOD_INPUTS = [
  "blood-ark-restore",
  "blood-ark-server/save.blood",
  "blood-ark-server/restore_record.blood",
  "blood-ark-server/restore_creature.blood",
  "blood-ark-server/restore_main.blood",
];

/** A crate dir and every crate it reaches through `path = "..."` dependencies, repo-relative. */
export function pathDepClosure(root: string, crates: string[]): string[] {
  const seen = new Set<string>();
  const todo = [...crates];
  while (todo.length) {
    const dir = todo.pop()!;
    if (seen.has(dir)) continue;
    seen.add(dir);
    const toml = join(root, dir, "Cargo.toml");
    if (!existsSync(toml)) continue;
    for (const m of readFileSync(toml, "utf8").matchAll(/^\s*[\w-]+\s*=\s*\{[^}\n]*\bpath\s*=\s*"([^"]+)"/gm)) {
      todo.push(posix.normalize(posix.join(dir, m[1]!)));
    }
  }
  return [...seen].sort();
}

/** Files outside those crates that their code embeds (`include_str!`, `include_bytes!`). */
export function embeddedFiles(root: string, dirs: string[]): string[] {
  const out = new Set<string>();
  const scan = (dir: string) => {
    for (const e of existsSync(join(root, dir)) ? readdirSync(join(root, dir), { withFileTypes: true }) : []) {
      const file = `${dir}/${e.name}`;
      if (e.isDirectory()) {
        if (e.name !== "target" && e.name !== "node_modules") scan(file);
      } else if (e.name.endsWith(".rs")) {
        for (const m of readFileSync(join(root, file), "utf8").matchAll(/\binclude_(?:str|bytes)!\(\s*"(\.\.\/[^"]+)"/g)) {
          const to = posix.normalize(posix.join(dir, m[1]!));
          if (!dirs.some((d) => under(to, d))) out.add(to);
        }
      }
    }
  };
  dirs.forEach(scan);
  return [...out].sort();
}

/** The Blood packages a crate's build.rs makes into the libraries it carries: the folders it names. */
export function carriedPackages(root: string, dirs: string[]): string[] {
  const named = dirs.flatMap((dir) => {
    const build = join(root, dir, "build.rs");
    if (!existsSync(build)) return [];
    return [...readFileSync(build, "utf8").matchAll(/"((?:\.\.\/)+blood-mods\/[\w-]+)"/g)].map((m) => posix.normalize(posix.join(dir, m[1]!)));
  });
  return [...new Set(named)].sort();
}

const crateInputs = (root: string, crates: string[]) => {
  const dirs = pathDepClosure(root, crates);
  return [...dirs, ...embeddedFiles(root, dirs), ...carriedPackages(root, dirs), ...RUST_WORKSPACE];
};
/** What `ark` and `arkswarm` compile from. */
export const panelRustInputs = (root: string) => crateInputs(root, PANEL_CRATES);
/** What the signed client payload compiles from; the mods it carries can be swapped without compiling (payload-mods.ts). */
export const payloadCode = (root: string) => crateInputs(root, PAYLOAD_CRATES);
export const payloadInputs = (root: string) => [...payloadCode(root), PAYLOAD_MODS];
/** The score's replay driver, whose own crates a change can break without anything shipped noticing. */
const SCORER_CRATES = ["truth/openark-server"];
/** The crates something we ship or score with is built from; any other is tested only when a change is in it. */
export const shippedCrates = (root: string) => pathDepClosure(root, [...SERVER_CRATES, ...PANEL_CRATES, ...PAYLOAD_CRATES, ...SCORER_CRATES]);

/** The cooked files of the built-in mods, as the game server loads them. */
export function modInputs(root: string): string[] {
  const dirs = builtinModDirs(root);
  return parseManifest(readFileSync(join(root, MANIFEST_FILE), "utf8")).flatMap((m) =>
    m.server_files.map((f) => `${posix.relative(root.replaceAll("\\", "/"), dirs.get(m.id)!.dist.replaceAll("\\", "/"))}/${f}`),
  );
}

export type Lane = "mods" | "server" | "panel" | "client" | "app";
export const LANES: Lane[] = ["mods", "server", "panel", "client", "app"];

/** Each lane's paths; a file under any of them ships that lane. */
export function lanePaths(root: string): Record<Lane, string[]> {
  return {
    mods: modInputs(root),
    server: [...SERVER_BLOOD_INPUTS, ...crateInputs(root, SERVER_CRATES)],
    panel: [...PANEL_BLOOD_INPUTS, ...RESTORE_BLOOD_INPUTS, ...panelRustInputs(root)],
    client: [...payloadInputs(root), MAP_PICTURES],
    app: APP_INPUTS,
  };
}

export const under = (file: string, path: string) => file === path || file.startsWith(`${path}/`);

/** The changed files that ship each lane (a lane with none is not shipped). */
export function laneChanges(changed: string[], paths: Record<Lane, string[]>): Record<Lane, string[]> {
  const out = {} as Record<Lane, string[]>;
  for (const lane of LANES) out[lane] = changed.filter((f) => paths[lane].some((p) => under(f, p)));
  return out;
}
