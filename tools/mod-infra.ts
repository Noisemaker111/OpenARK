// Static checks for mods and live features that ship inside OpenARK; part of `openark hygiene-check`.
// The declaration is BUILTIN_MODS_JSON in blood/panel/builtin_mods.blood.
import { readFileSync, readdirSync } from "node:fs";
import path from "node:path";

export interface BuiltinMod {
  id: string;
  name: string;
  source: "builtin";
  min_client_version: number;
  server_files: string[];
  toggle: { setting: string; file: string; json_key: string };
}

export const MANIFEST_FILE = "blood/panel/builtin_mods.blood";
const PANEL_SETTINGS = "blood/panel/settings.blood";
const CATALOGS = ["ark-render/crates/panel/static/settings.json", "blood/panel/catalog_data.blood"];
const CONTRACTS = "helpers/ark-contracts/src";
const SOURCE_ROOTS = ["ark-render/crates", "installer/src", "blood", "openark-blood-ui"];
const WATCHER_ROOT = "ark-render/crates/livemods/src";

/** Code that asks Steam for a mod, or tells ARK's installer to (which deletes the `.mod` of one it cannot find). */
const WORKSHOP_PATH = /\[ModInstaller\]|ModIDS=|workshop_download_item|download_batch_versions\(/;
/** For each such file: the lines that keep built-in mods out of it. */
export const WORKSHOP_GUARDS: Record<string, { file: string; line: string }[]> = {
  "ark-render/crates/panel/src/config.rs": [{ file: "ark-render/crates/panel/src/config.rs", line: "ids.retain(|id| id != DINO_BOOKS_MOD_ID);" }],
  "ark-render/crates/panel/src/modinstall.rs": [{ file: "ark-render/crates/panel/src/modinstall.rs", line: "id.to_string() == crate::config::DINO_BOOKS_MOD_ID" }],
  "ark-render/crates/ark-render/src/modsync/anon.rs": [{ file: "ark-render/crates/ark-render/src/modsync.rs", line: "builtin_mods::try_ensure_ready(w.id) || mod_ready(w)" }],
  "installer/src/workshop_install.rs": [{ file: "installer/src/workshop_install.rs", line: ".filter(|(id, _, _)| !crate::builtin_mods::is_builtin(*id))" }],
};

const WORLD_SAVE = /SavedArks|join\("Saved"\)|\.ark"/;

export interface ModInfraCheck { id: string; ok: boolean; detail: string }

export function parseManifest(source: string): BuiltinMod[] {
  const json = /BUILTIN_MODS_JSON: str = r#"([\s\S]*?)"#/.exec(source)?.[1];
  if (!json) throw new Error(`${MANIFEST_FILE} has no BUILTIN_MODS_JSON`);
  return JSON.parse(json) as BuiltinMod[];
}

/** Built-in mods the cluster lists that players cannot get yet. */
export function lockedOutBy(mods: BuiltinMod[], listed: string[], publishedClient: number): string[] {
  return mods
    .filter((m) => listed.includes(m.id) && publishedClient < m.min_client_version)
    .map((m) => `${m.name} (${m.id}) needs client ${m.min_client_version}, published is ${publishedClient}`);
}

/** Source without comments and without the trailing Rust test module. */
function code(text: string): string {
  return text.split(/\n#\[cfg\(test\)\]\s*\n(?:pub )?mod /)[0]!.replace(/^\s*\/\/.*$/gm, "");
}

function sources(root: string, dir: string): string[] {
  let entries;
  try {
    entries = readdirSync(path.join(root, dir), { withFileTypes: true });
  } catch {
    return [];
  }
  return entries.flatMap((e) => {
    const rel = `${dir}/${e.name}`;
    if (e.isDirectory()) return ["target", "node_modules", "dist", "tests"].includes(e.name) ? [] : sources(root, rel);
    return /\.(rs|blood|ts)$/.test(e.name) && !/(_tests?\.|\.test\.|\/tests\.rs$)/.test(rel) ? [rel] : [];
  });
}

export function checkModInfra(
  root: string,
  read: (rel: string) => string = (rel) => readFileSync(path.join(root, rel), "utf8"),
  files: string[] = SOURCE_ROOTS.flatMap((d) => sources(root, d)),
): ModInfraCheck[] {
  const bad: Record<string, string[]> = { manifest: [], "workshop-deletion": [], "client-lockstep": [], "save-path": [], "config-surface": [] };
  const text = (rel: string) => {
    try {
      return read(rel).replace(/\r\n/g, "\n");
    } catch {
      return "";
    }
  };

  let mods: BuiltinMod[] = [];
  try {
    mods = parseManifest(text(MANIFEST_FILE));
  } catch (e) {
    bad.manifest!.push((e as Error).message);
  }
  for (const m of mods) {
    if (m.source !== "builtin" || !/^\d+$/.test(m.id) || !m.server_files?.includes(`${m.id}.mod`) || !m.server_files.includes(m.id) || !m.toggle?.setting) {
      bad.manifest!.push(`${m.id}: needs source "builtin", server_files [<id>.mod, <id>] and a toggle`);
    }
    if (!(Number.isInteger(m.min_client_version) && m.min_client_version > 0)) bad["client-lockstep"]!.push(`${m.id}: min_client_version is not a version code`);
  }

  for (const file of files) {
    const src = code(text(file));
    if (WORKSHOP_PATH.test(src)) {
      const guards = WORKSHOP_GUARDS[file];
      if (!guards) bad["workshop-deletion"]!.push(`${file} reaches the Workshop and has no built-in exclusion listed in WORKSHOP_GUARDS`);
      for (const g of guards ?? []) {
        if (!code(text(g.file)).includes(g.line)) bad["workshop-deletion"]!.push(`${g.file} lost its built-in exclusion \`${g.line}\``);
      }
    }
    if (file.startsWith(WATCHER_ROOT) && WORLD_SAVE.test(src)) {
      // "SavedArks" is only ever the answer of save_folder, which reads the running map's own command line.
      const outside = src.replace(/fn save_folder\([\s\S]*?\n\}/, "");
      if (!/save_folder\(&[^;]*\/proc\/self\/cmdline/.test(src) || !/\.join\(folder\)/.test(src) || outside.includes("SavedArks")) {
        bad["save-path"]!.push(`${file} builds a world save path without save_folder(<this process's command line>)`);
      }
    }
  }
  for (const m of mods) {
    if (!text("ark-render/crates/panel/src/config.rs").includes(`: &str = "${m.id}";`)) {
      bad["workshop-deletion"]!.push(`${m.id} is not the id config.rs keeps out of [ModInstaller]`);
    }
  }

  const apply = /fn apply_settings\([\s\S]*?\n\}/.exec(text(PANEL_SETTINGS))?.[0] ?? "";
  const gate = apply.indexOf("check_builtin_mods(c, new)?");
  if (gate < 0 || gate > apply.indexOf("save_cluster(new)")) bad["client-lockstep"]!.push(`${PANEL_SETTINGS}: apply_settings must call check_builtin_mods before it saves`);
  if (!apply.includes("write_feature_toggles(")) bad["config-surface"]!.push(`${PANEL_SETTINGS}: apply_settings must call write_feature_toggles`);

  // Every live feature with an on/off switch in a settings file has that switch in `ark settings`.
  for (const file of sources(root, CONTRACTS)) {
    const src = code(text(file));
    const settingsFile = /const SETTINGS_FILE: &str = "([^"]+)"/.exec(src)?.[1];
    if (settingsFile && /pub enabled: bool/.test(src) && !mods.some((m) => m.toggle?.file === settingsFile)) {
      bad["config-surface"]!.push(`${settingsFile} has an \`enabled\` switch with no toggle in ${MANIFEST_FILE}`);
    }
  }
  for (const m of mods) {
    for (const catalog of CATALOGS) {
      const row = text(catalog).split(/\n\s*\{/).find((r) => r.includes(`"${m.toggle?.setting}"`));
      if (!row || !row.includes(`"${m.toggle.file}"`) || !/"kind":\s*"bool"/.test(row) || !/"apply_mode":\s*"live"/.test(row)) {
        bad["config-surface"]!.push(`${catalog} has no live bool setting ${m.toggle?.setting} for ${m.toggle?.file}`);
      }
    }
  }

  return Object.entries(bad).map(([id, problems]) => ({
    id: `mod-infra:${id}`,
    ok: problems.length === 0,
    detail: problems.length ? problems.join("; ") : "ok",
  }));
}
