// What each player-facing ship is built from: the paths whose change means players or servers get an update.
// app-release reads the client lists (payload, exe); the train (tools/train.ts) reads all three lanes to decide
// what waits to ship and in which order. Tools, docs and tests alone are in none of them, so they never ship.
import { existsSync, readFileSync } from "node:fs";
import { join, posix } from "node:path";

/** Paths the client payload (ark_payload.dll + d3d11.dll) compiles from: the two crates and every path
 *  dependency they reach (train.test.ts fails when a new one is missing; before Dec 21 the wheel, KO card
 *  and what-changed card in ark-ui were not here, so a change to them alone shipped nothing). */
export const PAYLOAD_INPUTS = [
  "ark-render/Cargo.toml",
  "ark-render/Cargo.lock",
  "ark-render/crates/ark-render",
  "ark-render/crates/ark-loader",
  "ark-render/crates/ark-loader-abi",
  "ark-render/crates/ark-mesh-preview",
  "ark-render/crates/ark-stream",
  "ark-render/crates/ark-ui",
  "ark-render/crates/arkrcon",
  "ark-render/crates/dino-motion",
  "ark-render/crates/dxbc",
  "ark-render/crates/ui-raster",
  "helpers",
  "games/evolved",
];
/** A change under any of these needs a new OpenARK.exe: the installer itself, the contracts it
 *  shares with the payload (helpers), the d3d11.dll loader it embeds, the site and the workflow
 *  that builds it. Everything else that changes only the payload ships payload-only. */
export const EXE_INPUTS = [
  "installer",
  "helpers",
  "ark-render/crates/ark-loader",
  "ark-render/crates/ark-loader-abi",
  "site",
  ".github/workflows/release.yml",
];

/** The server libraries `vps live` hot-swaps (live.ts SERVER_LIBS) and the panel binaries `vps panel` installs. */
const SERVER_CRATES = ["ark-render/crates/arkfix", "ark-render/crates/livemods"];
const PANEL_CRATES = ["ark-render/crates/panel", "ark-render/crates/arkswarm"];
const RUST_WORKSPACE = ["ark-render/Cargo.toml", "ark-render/Cargo.lock", "rust-toolchain"];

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

export type Lane = "server" | "panel" | "client";
export const LANES: Lane[] = ["server", "panel", "client"];

/** Each lane's paths; a file under any of them ships that lane. */
export function lanePaths(root: string): Record<Lane, string[]> {
  return {
    server: [...pathDepClosure(root, SERVER_CRATES), ...RUST_WORKSPACE],
    panel: [...pathDepClosure(root, PANEL_CRATES), ...RUST_WORKSPACE],
    client: [...new Set([...PAYLOAD_INPUTS, ...EXE_INPUTS])],
  };
}

export const under = (file: string, path: string) => file === path || file.startsWith(`${path}/`);

/** The changed files that ship each lane (a lane with none is not shipped). */
export function laneChanges(changed: string[], paths: Record<Lane, string[]>): Record<Lane, string[]> {
  const out = { server: [], panel: [], client: [] } as Record<Lane, string[]>;
  for (const lane of LANES) out[lane] = changed.filter((f) => paths[lane].some((p) => under(f, p)));
  return out;
}
