// The real-use step of `openark land`: which changes boot the accept rig (a second ARK) before landing.
//
// Jon, Dec 20: "checks launch a second game for some reason ... we made hot reload mods ... i wanted to use
// that", then Dec 21: no reloads into his game mid-work; verify offline (unit tests, `openark sim run` on
// testmaps), land, and the change reaches his game once afterwards through the queued in-game reload.
// So a change the hot-reload paths can carry lands with nothing to boot and is reported "ready for in-game
// reload". The rig stays only for what hot reload cannot carry: the d3d11.dll loader (loaded once per
// process), the OpenARK.exe installer and its release/update path, the rig's own tooling, and the contract
// the installer reads. tools/gate/real-use.test.ts fails if land routes a hot-reloadable change to the rig
// or asks for a reload before landing.

/** Files a running game cannot take without a fresh process, so the rig (`accept run`) proves them. */
export const COLD_ONLY: { prefix: string; why: string }[] = [
  { prefix: "ark-render/crates/ark-loader/", why: "the d3d11.dll loader is loaded once per ARK process" },
  { prefix: "ark-render/crates/ark-loader-abi/", why: "the loader ABI is fixed when d3d11.dll loads" },
  { prefix: "installer/", why: "OpenARK.exe installs and launches the game; it never runs inside it" },
  { prefix: "helpers/ark-contracts/", why: "the installer reads these contracts (update button, release feed)" },
  { prefix: "tools/release-version.ts", why: "release versions decide what the installer puts in Tiny" },
  ...["rig.ts", "scenarios.ts", "session.ts"].map((f) => ({ prefix: `tools/accept/${f}`, why: "the rig's own tooling is proven by running the rig" })),
  { prefix: "accept.json", why: "the rig scenarios themselves" },
];

/** Inputs of the client payload `openark dev` hot-swaps into a running Tiny (its build, symbols and staging). */
export const HOT_CLIENT = [
  "ark-render/Cargo.toml",
  "ark-render/Cargo.lock",
  "ark-render/crates/ark-render/",
  "games/evolved/arkpdb/",
  "helpers/",
  "tools/dev.ts",
  "tools/symbols.ts",
];

const under = (file: string, prefix: string) => (prefix.endsWith("/") ? file.startsWith(prefix) : file === prefix);
export const coldFiles = (changed: string[]) =>
  changed.flatMap((f) => COLD_ONLY.filter((c) => under(f, c.prefix)).slice(0, 1).map((c) => ({ file: f, why: c.why })));
export const hotClientFiles = (changed: string[]) =>
  changed.filter((f) => HOT_CLIENT.some((p) => under(f, p)) && !COLD_ONLY.some((c) => under(f, c.prefix)));

export type RealUseRoute =
  | { kind: "none"; why: string }
  | { kind: "after-land"; files: string[] }
  | { kind: "rig"; files: { file: string; why: string }[] };

/**
 * What land does for real use. `acceptOpen`: an accept.json scenario is not PROVEN on these files.
 * Hot-reloadable changes never go to the rig and never need a reload before landing; only COLD_ONLY files boot it.
 */
export function realUseRoute(changed: string[], acceptOpen: boolean): RealUseRoute {
  const cold = coldFiles(changed);
  if (cold.length && acceptOpen) return { kind: "rig", files: cold };
  const hot = hotClientFiles(changed);
  if (hot.length) return { kind: "after-land", files: hot };
  return { kind: "none", why: acceptOpen ? "the commits change nothing that runs in the game client" : "every accept scenario is already proven on these files" };
}
