#!/usr/bin/env bun
/**
 * Generates authoritative ASE-only panel data from primary sources:
 * 1. crates/panel/static/settings.json — filtered against ShooterGameServer.exe +
 *    ShooterGameServer.pdb (strips ASA/UE5 ghost keys & duplicate aliases, tags
 *    exact apply_mode: "live" | "dino_wipe" | "restart" and inverse flags).
 * 2. crates/panel/web/src/data/creatures.json — extracted from Obelisk's UE4 ASE
 *    dumps (arkutils/Obelisk data/asb/values.json + data/wiki/species.json).
 */
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const OBELISK_ONLY = process.argv.includes("--obelisk-only");
const SETTINGS_ONLY = process.argv.includes("--settings-only");

if (!OBELISK_ONLY) {
const ARK_DIRS = [
  process.env.ARK_DIR,
  "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK",
  "D:\\SteamLibrary\\steamapps\\common\\ARK",
].filter((p): p is string => Boolean(p && existsSync(p)));

const ARK_DIR = ARK_DIRS[0];
if (!ARK_DIR) {
  console.error("ARK install not found; set ARK_DIR");
  process.exit(1);
}

const SERVER_EXE = resolve(ARK_DIR, "ShooterGame/Binaries/Win64/ShooterGameServer.exe");
const SERVER_PDB = resolve(ARK_DIR, "ShooterGame/Binaries/Win64/ShooterGameServer.pdb");
const PDBSCAN = resolve(ROOT, "target/release/pdbscan.exe");

// ---- 1. Audit & clean settings.json against ShooterGameServer.exe + PDB ----
function dumpPdbFields(className: string): Set<string> {
  const out = execFileSync(PDBSCAN, [SERVER_PDB, "class", className], {
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
  });
  const fields = new Set<string>();
  for (const line of out.split(/\r?\n/)) {
    // Format: "  +0x1234 F32 XPMultiplier  (Some(4) bytes)"
    const m = line.match(/^\s+\+0x[0-9a-f]+\s+.+?\s+([A-Za-z_][A-Za-z0-9_]*)\s+\(/);
    if (m) fields.add(m[1].toLowerCase());
  }
  return fields;
}

const gmFields = new Set([
  ...dumpPdbFields("AShooterGameMode"),
  ...dumpPdbFields("AGameMode"),
  ...dumpPdbFields("AGameModeBase"),
]);
const wsFields = new Set([
  ...dumpPdbFields("APrimalWorldSettings"),
  ...dumpPdbFields("AWorldSettings"),
]);
const allReflected = new Set([...gmFields, ...wsFields]);

// Scan ShooterGameServer.exe for ASCII and UTF-16LE occurrences of setting names.
const exeBuf = readFileSync(SERVER_EXE);
const exeAscii = exeBuf.toString("latin1").toLowerCase();
const exeUtf16 = exeBuf.toString("utf16le").toLowerCase();

function existsInServerBinary(rawName: string): boolean {
  const base = rawName.replace(/\[[^\]]*\]$/, "").toLowerCase();
  const candidates = [base];
  if (base.startsWith("b")) candidates.push(base.slice(1));
  else candidates.push("b" + base);
  for (const c of candidates) {
    if (allReflected.has(c)) return true;
    if (exeAscii.includes(c) || exeUtf16.includes(c)) return true;
  }
  return false;
}

// Keys structurally unsafe to mutate mid-session or not reflected as hot-reloadable scalars.
const RESTART_ONLY = new Set([
  "serverpve",
  "serverhardcore",
  "activetotalconversion",
  "bonlyallowspecifiedengrams",
  "customdynamicconfigurl",
  "customlivetuningurl",
]);

// Scalar keys whose UProperty names on GameMode/GameState differ from the ini key name
// and are expanded by crates/livemods/src/live_settings.rs.
const LIVE_ALIASED_KEYS = new Set([
  "allowthirdpersonplayer",
  "showmapplayerlocation",
  "overridestructureplatformprevention",
  "maxstructuresinrange",
  "newmaxstructuresinrange",
  "globalvoicechat",
  "dontalwaysnotifyplayerjoined",
  "notributedownloads",
]);

const DINO_WIPE_KEYS = new Set([
  "overrideofficialdifficulty",
  "difficultyoffset",
  "dinocountmultiplier",
]);

const INVERSE_KEYS = new Set([
  "matingintervalmultiplier",
  "babycuddleintervalmultiplier",
  "daytimespeedscale",
  "layeggintervalmultiplier",
  "resourcesrespawnperiodmultiplier",
  "structureresistancemultiplier",
  "playerresistancemultiplier",
  "dinoresistancemultiplier",
  "tameddinoresistancemultiplier",
  "pvestructuredecayperiodmultiplier",
  "pvedinodecayperiodmultiplier",
]);

const DYNAMIC_CONFIG_KEYS = new Set([
  "tamingspeedmultiplier",
  "harvestamountmultiplier",
  "xpmultiplier",
  "matingintervalmultiplier",
  "matingspeedmultiplier",
  "babymaturespeedmultiplier",
  "egghatchspeedmultiplier",
  "babycuddleintervalmultiplier",
  "babyimprintamountmultiplier",
  "babyfoodconsumptionspeedmultiplier",
  "cropgrowthspeedmultiplier",
  "dinocharacterfooddrainmultiplier",
  "structuredamagemultiplier",
  "globalspoilingtimemultiplier",
  "pvestructuredecayperiodmultiplier",
  "pvedinodecayperiodmultiplier",
  "customrecipeeffectivenessmultiplier",
  "hexagonrewardmultiplier",
]);

const DUPLICATE_DROP = new Set([
  "ballowflyercarrypve",
  "bdisablestructuredecaypve",
]);

const settingsPath = resolve(ROOT, "crates/panel/static/settings.json");
const rawSettings = JSON.parse(readFileSync(settingsPath, "utf8")) as Array<{
  file: string;
  section: string;
  name: string;
  kind: string;
  default: string;
  topic: string;
  apply_mode?: string;
  inverse?: boolean;
}>;

const removed: string[] = [];
const cleaned = [];
const seen = new Set<string>();

for (const s of rawSettings) {
  const lower = s.name.toLowerCase();
  const base = lower.replace(/\[[^\]]*\]$/, "");
  if (DUPLICATE_DROP.has(lower)) {
    removed.push(`${s.name} (duplicate alias)`);
    continue;
  }
  const dedupKey = `${s.file}|${s.section}|${lower}`;
  if (seen.has(dedupKey)) continue;
  if (!existsInServerBinary(s.name)) {
    removed.push(s.name);
    continue;
  }
  seen.add(dedupKey);

  let apply_mode: "live" | "dino_wipe" | "restart" = "restart";
  const isScalar = s.kind === "number" || s.kind === "int" || s.kind === "bool";
  const inPdb =
    allReflected.has(base) ||
    (base.startsWith("b") ? allReflected.has(base.slice(1)) : allReflected.has("b" + base));

  if (DINO_WIPE_KEYS.has(lower)) {
    apply_mode = "dino_wipe";
  } else if (isScalar && !RESTART_ONLY.has(lower) && (inPdb || DYNAMIC_CONFIG_KEYS.has(lower) || LIVE_ALIASED_KEYS.has(lower))) {
    apply_mode = "live";
  }

  const entry: Record<string, unknown> = {
    file: s.file,
    section: s.section,
    name: s.name,
    kind: s.kind,
    default: s.default,
    topic: s.topic,
    apply_mode,
  };
  if (INVERSE_KEYS.has(lower)) entry.inverse = true;
  cleaned.push(entry);
}

writeFileSync(settingsPath, JSON.stringify(cleaned, null, 2) + "\n");
const counts = cleaned.reduce(
  (acc, s) => {
    const m = String(s.apply_mode);
    acc[m] = (acc[m] || 0) + 1;
    return acc;
  },
  {} as Record<string, number>,
);
  console.log(
    `settings.json: kept ${cleaned.length} verified ASE keys (removed ${removed.length} ASA/ghost/dup keys). Modes:`,
    counts,
  );
  if (SETTINGS_ONLY) process.exit(0);
}

// ---- 2. Generate creatures.json & recipes.json from Obelisk ASE UE4 dumps ----
console.log("Fetching Obelisk ASE species, engrams, and items data...");
const [asbRes, wikiRes, engramsRes, itemsRes] = await Promise.all([
  fetch("https://raw.githubusercontent.com/arkutils/Obelisk/master/data/asb/values.json"),
  fetch("https://raw.githubusercontent.com/arkutils/Obelisk/master/data/wiki/species.json"),
  fetch("https://raw.githubusercontent.com/arkutils/Obelisk/master/data/wiki/engrams.json"),
  fetch("https://raw.githubusercontent.com/arkutils/Obelisk/master/data/wiki/items.json"),
]);
const asb = (await asbRes.json()) as { species: Array<any> };
const wiki = (await wikiRes.json()) as { species: Array<any> };
const engramsData = (await engramsRes.json()) as { engrams: Array<any> };
const itemsData = (await itemsRes.json()) as { items: Array<any> };

const normBp = (bp: string) => bp.toLowerCase().replace(/_c$/, "");
const wikiByBp = new Map<string, any>();
for (const w of wiki.species || []) {
  if (w.bp) wikiByBp.set(normBp(String(w.bp)), w);
}

const ICON_SLUGS: Record<string, string> = {
  rex: "rex",
  giganotosaurus: "giga",
  therizinosaur: "theri",
  argentavis: "argy",
  ankylosaurus: "anky",
  raptor: "raptor",
  dodo: "dodo",
  quetzal: "quetzal",
  "fire wyvern": "wyvern",
  "lightning wyvern": "wyvern",
  "poison wyvern": "wyvern",
  "ice wyvern": "wyvern",
};

const HEADSHOT_MULT: Record<string, number> = {
  argentavis: 2.5,
  pteranodon: 2.5,
  raptor: 3.0,
  trike: 0.15,
  triceratops: 0.15,
  doedicurus: 1.0,
  carbonemys: 1.0,
  "snow owl": 2.5,
  tapejara: 2.5,
  griffin: 2.5,
};

const PRIORITY_NAMES = [
  "Rex",
  "Giganotosaurus",
  "Therizinosaur",
  "Argentavis",
  "Ankylosaurus",
  "Doedicurus",
  "Pteranodon",
  "Raptor",
  "Quetzal",
  "Fire Wyvern",
  "Lightning Wyvern",
  "Poison Wyvern",
  "Ice Wyvern",
  "Baryonyx",
  "Thylacoleo",
  "Yutyrannus",
  "Daeodon",
  "Megatherium",
  "Spino",
  "Triceratops",
  "Stegosaurus",
  "Parasaur",
  "Dodo",
  "Castoroides",
  "Otter",
  "Snow Owl",
  "Managarmr",
  "Rock Drake",
  "Shadowmane",
  "Maewing",
  "Carcharodontosaurus",
  "Griffin",
  "Desmodus",
  "Rhyniognatha",
  "Sinomacrops",
  "Velonasaur",
  "Karkinos",
  "Ravager",
  "Bloodstalker",
  "Ferox",
  "Magmasaur",
  "Deinonychus",
  "Mantis",
  "Basilisk",
  "Gacha",
  "Gasbags",
  "Andrewsarchus",
  "Fjordhawk",
];

const BAD_VARIANT = /Alpha|Brute|Corrupted|Summoned|Mission|VR|Malfunctioned|Enraged|Boss|Mega|Untameable|Aberrant|GenesisX|Genesis2R|Ghost|Skeletal|Zombie|Chalk|Bone|Event|Minion|Swarm|Hunt|Gauntlet/i;
const BAD_NAME = /^(Alpha|Brute|Corrupted|Enraged|Malfunctioned|VR|Summoned|Mission|Beta|Gamma|Mega|Dodowyvern|DodoRex|Aberrant |X-|R-|Skeletal |Ghost |Zombie |Bunny |Party |Super |Chalk |Tek Stryder Rig)/i;

const seenNames = new Set<string>();
const creatures: Array<Record<string, unknown>> = [];

for (const s of asb.species || []) {
  const name = String(s.name || "").trim();
  if (!name || BAD_NAME.test(name)) continue;
  const variants: string[] = Array.isArray(s.variants) ? s.variants : [];
  if (variants.some((v) => BAD_VARIANT.test(v))) continue;
  if (seenNames.has(name.toLowerCase())) continue;

  const stats = s.fullStatsRaw;
  if (!Array.isArray(stats) || !stats[0] || !stats[2]) continue;
  const t = s.taming;
  const b = s.breeding;
  if (!t && !b) continue;
  if ((!t || (!t.violent && !t.nonViolent && !(t.affinityNeeded0 > 0))) && !b) continue;

  const hpBase = Number(stats[0][0]) || 0;
  const hpWildFrac = Number(stats[0][1]) || 0;
  const torporBase = Number(stats[2][0]) || 0;
  const torporWildFrac = Number(stats[2][1]) || 0;
  const weightBase = Array.isArray(stats[7]) ? Number(stats[7][0]) || 0 : 0;
  if (hpBase <= 0 || torporBase <= 0) continue;

  const w = s.blueprintPath ? wikiByBp.get(normBp(String(s.blueprintPath))) : null;
  const flags: string[] = Array.isArray(w?.flags) ? w.flags : [];
  const team = String(w?.targetingTeamName || "");
  const diet =
    flags.includes("isCarnivore") || /^Carnivores/i.test(team)
      ? "carnivore"
      : flags.includes("isHerbivore") || /^Herbivores/i.test(team)
        ? "herbivore"
        : "other";
  const flyer =
    flags.includes("isFlyer") ||
    flags.includes("isFlyerDino") ||
    /wyvern|argentavis|pteranodon|quetzal|griffin|tapejara|snow owl|pelagornis|lymantria|desmodus|rhyniognatha|astrocetus|astrodelphis|voidwyrm|tropeognathus|sinomacrops/i.test(name);

  seenNames.add(name.toLowerCase());
  const hatchSec = b ? (Number(b.incubationTime) || Number(b.gestationTime) || 0) : 0;
  const gestation = Boolean(b && Number(b.gestationTime) > 0 && !(Number(b.incubationTime) > 0));
  const matureSec = b ? Number(b.maturationTime) || 0 : 0;
  const matingSec = b ? Number(b.matingCooldownMin) || 0 : 0;
  const traps: string[] = Array.isArray(s.immobilizedBy) ? s.immobilizedBy.map(String) : [];
  const baseDmg = Number(w?.attack?.defaultDmg) || 0;
  const baseXP = Number(w?.death?.baseXP) || 0;
  const dragWeight = Number(w?.dragWeight) || 0;

  creatures.push({
    name,
    icon: ICON_SLUGS[name.toLowerCase()] || (flyer ? "argy" : "rex"),
    diet,
    flyer,
    rideable: flags.includes("allowRiding"),
    dragWeight,
    baseDmg,
    baseXP,
    hp: Math.round(hpBase),
    hpWild: +(hpBase * hpWildFrac).toFixed(1),
    torpor: Math.round(torporBase),
    torporWild: +(torporBase * torporWildFrac).toFixed(2),
    weight: Math.round(weightBase),
    headMult: HEADSHOT_MULT[name.toLowerCase()] ?? 1.0,
    violent: Boolean(t?.violent) || (flags.includes("canBeTorpid") && flags.includes("isTameable") && !t?.nonViolent),
    passive: Boolean(t?.nonViolent),
    aff0: t?.affinityNeeded0 ? Math.round(t.affinityNeeded0) : 0,
    affPL: t?.affinityIncreasePL ? +Number(t.affinityIncreasePL).toFixed(1) : 0,
    foodPS: t?.foodConsumptionBase
      ? +(Number(t.foodConsumptionBase) * (Number(t.foodConsumptionMult) || 100)).toFixed(4)
      : 0.35,
    torporPS: t?.torporDepletionPS0 ? +(Number(t.torporDepletionPS0) * 10).toFixed(3) : 1.0,
    hatchMin: hatchSec > 0 ? Math.round(hatchSec / 60) : 0,
    gestation,
    matureMin: matureSec > 0 ? Math.round(matureSec / 60) : 0,
    matingMin: matingSec > 0 ? Math.round(matingSec / 60) : 0,
    eggTempMin: b && Number.isFinite(Number(b.eggTempMin)) ? Math.round(Number(b.eggTempMin)) : null,
    eggTempMax: b && Number.isFinite(Number(b.eggTempMax)) ? Math.round(Number(b.eggTempMax)) : null,
    traps,
  });
}

creatures.sort((a, b) => {
  const ai = PRIORITY_NAMES.indexOf(String(a.name));
  const bi = PRIORITY_NAMES.indexOf(String(b.name));
  if (ai >= 0 && bi >= 0) return ai - bi;
  if (ai >= 0) return -1;
  if (bi >= 0) return 1;
  return String(a.name).localeCompare(String(b.name));
});

const outPath = resolve(ROOT, "crates/panel/web/src/data/creatures.json");
mkdirSync(dirname(outPath), { recursive: true });
writeFileSync(outPath, JSON.stringify(creatures) + "\n");
console.log(`creatures.json: wrote ${creatures.length} verified ASE species (${(readFileSync(outPath).length / 1024).toFixed(1)} KB)`);

// ---- 3. Generate recipes.json (engrams + crafting recipes from Obelisk) ----
const classToName = new Map<string, string>();
for (const it of itemsData.items || []) {
  if (!it.bp || !it.name) continue;
  const cls = String(it.bp).split(".").pop() || "";
  if (cls && !classToName.has(cls)) classToName.set(cls, String(it.name));
}
const engramByItem = new Map<string, { level: number; ep: number }>();
for (const eg of engramsData.engrams || []) {
  const ibp = String(eg.itemBlueprintPath || "").toLowerCase();
  if (!ibp) continue;
  const level = Number(eg.requirements?.characterLevel) || 0;
  const ep = Number(eg.requirements?.engramPoints) || 0;
  if (!engramByItem.has(ibp) || level > 0) engramByItem.set(ibp, { level, ep });
}

const cleanClassName = (cls: string): string => {
  if (classToName.has(cls)) return classToName.get(cls)!;
  return cls
    .replace(/^PrimalItem(Resource|Consumable|Armor|Weapon|Ammo|Structure|Artifact|Trophy)?_/, "")
    .replace(/_C$/, "")
    .replace(/([a-z])([A-Z])/g, "$1 $2")
    .replace(/_/g, " ")
    .trim();
};

const seenRecipes = new Set<string>();
const recipes: Array<Record<string, unknown>> = [];
for (const it of itemsData.items || []) {
  const name = String(it.name || "").trim();
  const recipe = it.crafting?.recipe;
  if (!name || !Array.isArray(recipe) || recipe.length === 0) continue;
  if (/^(Skin|Chibi|Admin |Test |Mission |Genesis )/i.test(name)) continue;
  const key = name.toLowerCase();
  if (seenRecipes.has(key)) continue;
  seenRecipes.add(key);

  const eg = it.bp ? engramByItem.get(String(it.bp).toLowerCase()) : undefined;
  const ingredients = recipe.map((r: any) => [
    Math.max(1, Math.round(Number(r.qty) || 1)),
    cleanClassName(String(r.type || "")),
  ]);
  recipes.push({
    name,
    level: eg?.level ?? 0,
    ep: eg?.ep ?? 0,
    xp: +(Number(it.crafting?.xp) || 0).toFixed(2),
    recipe: ingredients,
  });
}
recipes.sort((a, b) => String(a.name).localeCompare(String(b.name)));
const recPath = resolve(ROOT, "crates/panel/static/recipes.json");
writeFileSync(recPath, JSON.stringify(recipes) + "\n");
console.log(`recipes.json: wrote ${recipes.length} verified ASE crafting recipes (${(readFileSync(recPath).length / 1024).toFixed(1)} KB)`);
