// Static checks for mods and live features that ship inside OpenARK; part of `openark hygiene-check`.
// The declaration is BUILTIN_MODS_JSON in blood/panel/builtin_mods.blood.
import { createHash } from "node:crypto";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import path from "node:path";
import { extractTextureFromUasset } from "../ark-render/tools/ark-assets";
import { CRAFTING_STATIONS } from "../ark-render/tools/mod/stations";
import { checkCookedTexture, findCdoAndClass, parseExportProperties, parsePackage, resolveIndex, type UPropVal } from "./sim/uasset-props";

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
  "openark-blood-ui/mod_install.blood": [{ file: "openark-blood-ui/mod_install.blood", line: "if is_builtin_mod(m.id) { continue }" }],
  "installer/src/workshop_install.rs": [{ file: "installer/src/workshop_install.rs", line: ".filter(|(id, _, _)| !crate::builtin_mods::is_builtin(*id))" }],
};

const WORLD_SAVE = /SavedArks|join\("Saved"\)|\.ark"/;

export interface ModInfraCheck { id: string; ok: boolean; detail: string }

export function parseManifest(source: string): BuiltinMod[] {
  const json = /BUILTIN_MODS_JSON: str = r#"([\s\S]*?)"#/.exec(source)?.[1];
  if (!json) throw new Error(`${MANIFEST_FILE} has no BUILTIN_MODS_JSON`);
  return JSON.parse(json) as BuiltinMod[];
}

export function builtinModDirs(root: string) {
  const modRoot = path.join(root, "ark-render/tools/mod");
  const byId = new Map<string, { dist: string; folder: string; nonCraftableItems: Set<string> }>();
  if (!existsSync(modRoot)) return byId;
  for (const entry of readdirSync(modRoot, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue;
    const dir = path.join(modRoot, entry.name);
    const file = path.join(dir, "mod.json");
    if (!existsSync(file)) continue;
    const mod = JSON.parse(readFileSync(file, "utf8"));
    if (byId.has(mod.id)) throw new Error(`duplicate built-in mod source for ${mod.id}`);
    byId.set(mod.id, { dist: path.join(dir, "dist"), folder: mod.folder ?? mod.name.replace(/[^A-Za-z0-9_]/g, ""),
      nonCraftableItems: new Set((mod.nonCraftableItems ?? []).map((name: string) => name.toLowerCase())) });
  }
  return byId;
}

function packageRef(value: UPropVal | undefined, owner = ""): string | undefined {
  if (!value || typeof value !== "object" || !("$ref" in value) || !("objectName" in value)) return;
  if (typeof value.packagePath === "string") return `${value.packagePath}.${value.objectName}`.toLowerCase();
  if (owner && value.kind === "export") return `${owner}.${value.objectName}`.toLowerCase();
}

const STATIONS = new Map(CRAFTING_STATIONS.map((s) => [s.inventory.toLowerCase(), s.structures.map((c) => c.toLowerCase())]));

/** Inspect the packages being shipped, including the bytes of each icon's highest mip. */
export function checkCookedMod(dir: string, folder: string, nonCraftableItems = new Set<string>()): string[] {
  const problems: string[] = [];
  const classes = new Map<string, { parent: string; props: ReturnType<typeof parseExportProperties> }>();
  const textures = new Map<string, Buffer>();
  for (const file of readdirSync(dir, { recursive: true, withFileTypes: true })) {
    if (!file.isFile() || !file.name.endsWith(".uasset")) continue;
    const abs = path.join(file.parentPath, file.name);
    const rel = path.relative(dir, abs).replaceAll("\\", "/").slice(0, -7);
    const owner = `/Game/Mods/${folder}/${rel}`;
    const buffer = readFileSync(abs);
    const pkg = parsePackage(buffer, abs);
    const { cdo, bpClass } = findCdoAndClass(pkg);
    if (cdo && bpClass) {
      const parent = resolveIndex(pkg, bpClass.superIndex);
      classes.set(`${owner}.${bpClass.objectName}`.toLowerCase(),
        { parent: packageRef(parent, owner) ?? "", props: parseExportProperties(pkg, cdo) });
    }
    for (const exp of pkg.exports) {
      const type = resolveIndex(pkg, exp.classIndex);
      if (exp.outerIndex === 0 && packageRef(type) === "/script/engine.texture2d") {
        textures.set(`${owner}.${exp.objectName}`.toLowerCase(), buffer);
        try {
          checkCookedTexture(pkg, exp);
        } catch (e) {
          problems.push(`${rel}: the game cannot read this texture (${(e as Error).message})`);
        }
      }
    }
  }
  const array = (v: UPropVal | undefined): UPropVal[] => Array.isArray(v) ? v : [];
  const kind = (ref: string, pattern: RegExp) => {
    const visited = new Set<string>();
    while (ref && !visited.has(ref)) {
      if (pattern.test(ref.split(".").at(-1)!)) return true;
      visited.add(ref);
      ref = classes.get(ref)?.parent ?? "";
    }
    return false;
  };
  const gameData = [...classes].filter(([ref]) => kind(ref, /^primalgamedata/));
  if (gameData.length === 0) problems.push("missing cooked PrimalGameData");
  const registered = new Set<string>();
  const givesBlueprint = new Set<string>();
  const stationItems = new Map<string, Set<string>>();
  for (const [ref, { props }] of gameData) {
    const owner = ref.split(".")[0]!;
    for (const entry of array(props.AdditionalEngramBlueprintClasses)) {
      const engram = packageRef(entry, owner);
      const item = engram && packageRef(classes.get(engram)?.props.BluePrintEntry, engram.split(".")[0]);
      if (engram && item && classes.has(item) && kind(engram, /^primalengramentry$/)) {
        registered.add(item);
        if (classes.get(engram)!.props.bGiveBlueprintToPlayerInventory !== false) givesBlueprint.add(item);
      }
      else problems.push(`${ref}: invalid local engram or BluePrintEntry ${engram ?? "(null)"}`);
    }
    for (const row of array(props.AdditionalStructureEngrams)) {
      if (!row || typeof row !== "object" || !("ForClass" in row)) continue;
      const station = packageRef(row.ForClass, owner);
      if (!station) continue;
      const items = stationItems.get(station) ?? new Set<string>();
      for (const value of array(row.ClassAdditions)) {
        const item = packageRef(value, owner);
        if (item) items.add(item);
      }
      stationItems.set(station, items);
    }
  }
  const artwork = new Map<string, string>();
  for (const [ref, { props }] of classes) {
    if (!kind(ref, /^primalitem/)) continue;
    const owner = ref.split(".")[0]!;
    const label = owner.split("/").at(-1)!;
    const charges = props.BaseCraftingResourceRequirements;
    if (!nonCraftableItems.has(label) || charges !== undefined || registered.has(ref)
      || props.CraftingRequiresInventoryComponent !== undefined) {
      if (!registered.has(ref)) problems.push(`${label}: no registered EngramEntry in AdditionalEngramBlueprintClasses`);
      const ingredients = array(charges);
      if (!ingredients.length || ingredients.some((row) => !row || typeof row !== "object"
        || !("BaseResourceRequirement" in row) || typeof row.BaseResourceRequirement !== "number"
        || !Number.isFinite(row.BaseResourceRequirement) || row.BaseResourceRequirement <= 0
        || !packageRef(row.ResourceItemType)?.endsWith("_c"))) {
        problems.push(`${label}: empty or invalid BaseCraftingResourceRequirements`);
      }
      const requirements = array(props.CraftingRequiresInventoryComponent);
      for (const value of requirements) {
        const inventory = packageRef(value, owner);
        const structures = inventory && STATIONS.get(inventory);
        if (!structures) problems.push(`${label}: unknown crafting station ${inventory ?? "(null)"}`);
        for (const structure of structures || []) {
          if (!stationItems.get(structure)?.has(ref)) problems.push(`${label}: not in AdditionalStructureEngrams for ${structure.split(".").at(-1)}`);
        }
      }
      if (requirements.length && givesBlueprint.has(ref)) {
        problems.push(`${label}: station-only item whose engram leaves bGiveBlueprintToPlayerInventory on, so it shows in the player's own crafting menu`);
      }
    }
    const icon = packageRef(props.ItemIcon, owner);
    const buffer = icon && textures.get(icon);
    if (!buffer) {
      problems.push(`${label}: ItemIcon must reference a cooked custom Texture2D in this mod (found ${icon ?? "none"})`);
      continue;
    }
    try {
      const mip = extractTextureFromUasset(buffer);
      if (!mip.rgba.some((byte, i) => i % 4 === 3 && byte > 0)) throw new Error("transparent mip");
      const digest = createHash("sha256").update(`${mip.width}x${mip.height}:`).update(mip.rgba).digest("hex");
      const other = artwork.get(digest);
      if (other) problems.push(`${label}: ItemIcon duplicates ${other}`);
      else artwork.set(digest, label);
    } catch (e) {
      problems.push(`${label}: invalid cooked icon mip (${(e as Error).message})`);
    }
  }
  return problems;
}

export function checkBuiltinCookedMods(root: string, mods: BuiltinMod[]): ModInfraCheck {
  const problems: string[] = [];
  try {
    const dirs = builtinModDirs(root);
    for (const mod of mods) {
      try {
        const source = dirs.get(mod.id);
        if (!source) throw new Error("missing mod.json and cooked dist");
        problems.push(...checkCookedMod(path.join(source.dist, mod.id), source.folder, source.nonCraftableItems)
          .map((problem) => `${mod.id}: ${problem}`));
      } catch (e) {
        problems.push(`${mod.id}: ${(e as Error).message}`);
      }
    }
  } catch (e) {
    problems.push((e as Error).message);
  }
  return { id: "mod-infra:cooked-mods", ok: problems.length === 0, detail: problems.join("; ") || "ok" };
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

  return [...Object.entries(bad).map(([id, problems]) => ({
    id: `mod-infra:${id}`,
    ok: problems.length === 0,
    detail: problems.length ? problems.join("; ") : "ok",
  })), checkBuiltinCookedMods(root, mods)];
}

if (import.meta.main) {
  const checks = checkModInfra(process.cwd());
  const violations = checks.filter((check) => !check.ok).map((check) => `${check.id}: ${check.detail}`);
  if (violations.length) {
    if (process.argv.includes("--json")) {
      console.log(JSON.stringify({ ok: false, files_scanned: 0, checks, violations }));
    } else {
      for (const problem of violations) console.error(problem);
    }
    process.exitCode = 1;
  }
}
