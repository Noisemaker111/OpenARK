// Writes gear_items.blood from the cooked survivor armor, firearm and ammunition Blueprints:
// `bun gen-gear.ts`.
import { $ } from "bun";
import { readdirSync } from "node:fs";

const content = `${process.env.ARK_DIR ?? "/srv/ark/server"}/ShooterGame/Content`;
// Items the catalog already has its own constant for.
const handWritten = new Set([
  "PrimalItem_WeaponOneShotRifle", "PrimalItem_WeaponGun", "PrimalItem_WeaponBow", "PrimalItem_WeaponSpear",
  "PrimalItemAmmo_SimpleBullet", "PrimalItemAmmo_SimpleRifleBullet", "PrimalItemAmmo_TranqDart",
  "PrimalItemAmmo_ArrowStone", "PrimalItemAmmo_ArrowTranq", "PrimalItem_WeaponTekRifle", "PrimalItemArmor_TekHelmet",
]);
const slots = ["Hat", "Shirt", "Pants", "Boots", "Gloves"];
// Weapon classes a client fires over weapon-actor RPCs the server answers.
const families: Record<string, number> = { ShooterWeapon_Instant: 1, ShooterWeapon_Projectile: 2, PrimalWeaponBow: 3 };

const dumps = new Map<string, Promise<string>>();
const dump = (path: string) => {
  let d = dumps.get(path);
  if (!d) {
    d = $`openark-cli asset dump ${`${content}/${path.replace("/Game/", "")}.uasset`} --inherit`.text();
    dumps.set(path, d);
  }
  return d;
};
const value = (text: string, key: string) =>
  text.match(new RegExp(`^ +${key.replace(/[[\]]/g, "\\$&")} = (.*)$`, "m"))?.[1];
const stat = (text: string, index: number) =>
  Number(text.match(new RegExp(`^ +ItemStatInfos\\[${index}\\] = ItemStatInfo\\(.*?InitialValueConstant=(-?[0-9.]+)`, "m"))?.[1] ?? 0);
const objectPath = (v: string | undefined) => v?.match(/'(\/Game\/[^.']+)\./)?.[1];

/** The native class a Blueprint package derives from. */
async function nativeParent(path: string): Promise<string> {
  for (let depth = 0, at = path; depth < 16; depth++) {
    const parent = (await dump(at)).match(/parent=(\S+)/)?.[1];
    if (!parent) break;
    if (parent.startsWith("/Script/")) return parent.split(".").pop()!;
    at = parent.split(".")[0];
  }
  return "";
}

const files = [...new Bun.Glob("**/PrimalItem{_Weapon,Armor_,Ammo_}*.uasset").scanSync(content)]
  .filter((f) => !f.startsWith("Mods/") && !/Saddle|Skin|Base|Generic|Hunt|Gauntlet|Mission|\/Test\/|Example|Maze|LifeSupport/i.test(f))
  .sort();

type Row = { path: string; weight: number; stack: number; slot: number; family: number; armor: number; durability: number; hypo: number; hyper: number; melee?: number };
const rows: Row[] = [];
const skipped: string[] = [];
const items = files.map((f) => ({ stem: f.replace(/^.*\/|\.uasset$/g, ""), path: `/Game/${f.replace(/\.uasset$/, "")}` }));
await Promise.all(items.map((i) => dump(i.path)));

const gunAmmo = new Set<string>();
for (const item of items) {
  const text = await dump(item.path);
  if (handWritten.has(item.stem)) continue;
  const weight = value(text, "BaseItemWeight");
  if (weight === undefined) continue;
  const row: Row = {
    path: `${item.path}.${item.stem}_C`,
    weight: Number(weight),
    stack: Number(value(text, "MaxItemQuantity") ?? 1),
    slot: 255,
    family: 0,
    armor: stat(text, 1),
    durability: stat(text, 2),
    hypo: stat(text, 5),
    hyper: stat(text, 7),
  };
  if (item.stem.startsWith("PrimalItemArmor_")) {
    const type = value(text, "MyEquipmentType")?.match(/::(\w+)/)?.[1] ?? "Hat";
    row.slot = slots.indexOf(type);
    // Shields, costumes, trophies and tek belts are not worn in the five armor slots.
    if (row.slot < 0 || row.armor <= 0) { skipped.push(item.stem); continue; }
    rows.push(row);
    continue;
  }
  if (item.stem.startsWith("PrimalItem_Weapon")) {
    const weapon = objectPath(value(text, "WeaponTemplate"));
    if (!weapon) continue;
    row.family = families[await nativeParent(weapon)] ?? 0;
    if (!row.family) continue;
    const ammo = objectPath(value(await dump(weapon), "WeaponAmmoItemTemplate"));
    if (ammo) gunAmmo.add(ammo);
    rows.push(row);
    continue;
  }
}
// Ammunition: what those weapons load, and what can be dragged onto them.
for (const item of items.filter((i) => i.stem.startsWith("PrimalItemAmmo_") && !handWritten.has(i.stem))) {
  const text = await dump(item.path);
  const onto = objectPath(value(text, "AmmoSupportDragOntoWeaponItemWeaponTemplate"));
  if (!gunAmmo.has(item.path) && !(onto && (await nativeParent(onto)) in families)) continue;
  rows.push({
    path: `${item.path}.${item.stem}_C`,
    weight: Number(value(text, "BaseItemWeight") ?? 0),
    stack: Number(value(text, "MaxItemQuantity") ?? 1),
    slot: 255, family: 0, armor: 0, durability: 0, hypo: 0, hyper: 0,
  });
}
rows.sort((a, b) => a.path.localeCompare(b.path));

// Structures the generic storage/wiring code serves, appended after the sorted rows so earlier item
// kinds keep their numbers; new rows only go at the end. `role` picks the server behaviour.
const role = { craft: 0, generator: 1, junction: 2, cable: 3, device: 4, turret: 5, explosive: 6, pipe: 7, tap: 8, crop: 9, wall: 10, ceiling: 11, doorframe: 12, door: 13, windowWall: 14, window: 15, manned: 16, foundation: 17, fixture: 18, hatchframe: 19, triFoundation: 20, triCeiling: 21 };
const stationStructures: [string, number][] = [
  ["MortarAndPestle", role.craft], ["StorageBox_AnvilBench", role.craft], ["StorageBox_Fabricator", role.craft],
  ["Electric/ElectricGenerator", role.generator], ["Electric/ElectricJunction", role.junction],
  ["Electric/ElectricCableStraight", role.cable], ["Electric/Electric_Cable_Vertical", role.cable],
  ["Electric/ElectricCableDiagonal", role.cable], ["Electric/ElectricCableIntersection", role.cable],
  ["Electric/AirConditioner", role.device], ["Electric/IceBox", role.device],
  ["BuildingBases/StructureTurretBaseBP", role.turret], ["BuildingBases/StructureTurretBaseBP_Heavy", role.turret],
  ["C4Charge", role.explosive],
];
const first = 197;
type Station = { item: number; role: number; className: string; path: string; component: string; health: number; half: number[]; greenhouse: boolean; lift: number; boxed: boolean; mounted: boolean };
const stations: Station[] = [];
const itemRow = async (item: string, slot = 255, family = 0): Promise<Row> => {
  const text = await dump(item);
  // A stock client refuses to use an item whose durability is cooked on but sent as zero.
  const wears = value(text, "bUseItemDurability");
  return {
    path: `${item}.${item.split("/").pop()}_C`,
    weight: Number(value(text, "BaseItemWeight") ?? 0),
    stack: Number(value(text, "MaxItemQuantity") ?? 1),
    slot, family, armor: 0, durability: wears === "true" ? stat(text, 2) || 100 : family && wears !== "false" ? stat(text, 2) : 0, hypo: 0, hyper: 0,
  };
};
/** The inventory component variable, declared on the Blueprint or one of its parents (water taps). */
async function inventoryComponent(path: string): Promise<string> {
  for (let depth = 0, at = path; depth < 8; depth++) {
    const text = await dump(at);
    const found = text.match(/variables declared: .*?(PrimalInventory\S+)/)?.[1];
    if (found) return found;
    const parent = text.match(/parent=(\S+)/)?.[1];
    if (!parent || parent.startsWith("/Script/")) break;
    at = parent.split(".")[0];
  }
  return "";
}
async function addStation(stem: string, kind: number) {
  const path = stem.startsWith("/Game/") ? stem : `/Game/PrimalEarth/Structures/${stem}`;
  const name = stem.split("/").pop()!;
  const text = await dump(path);
  const item = objectPath(value(text, "ConsumesPrimalItem"));
  if (!item) throw new Error(`${path} cooks no ConsumesPrimalItem`);
  const extent = value(text, "PlacementEncroachmentBoxExtent")?.match(/X=([0-9.]+), Y=([0-9.]+), Z=([0-9.]+)/);
  // A crate's loot may already carry the piece's item: one item, one catalog row.
  const known = rows.findIndex((r) => r.path.startsWith(`${item}.`));
  stations.push({
    item: known >= 0 ? known : rows.length,
    role: kind,
    className: `${name}_C`,
    path: `${path}.${name}_C`,
    component: await inventoryComponent(path),
    health: Number(value(text, "Health") ?? 0),
    half: extent ? extent.slice(1).map(Number) : [0, 0, 0],
    greenhouse: (Number(value(text, "DefaultStasisComponentOctreeFlags") ?? 0) & 0x80000) !== 0,
    lift: 0,
    boxed: false,
    mounted: value(text, "bRequiresPlacingOnWall") === "true" || value(text, "bTakeAnythingAsGround") === "true",
  });
  if (known < 0) rows.push(await itemRow(item));
}
for (const [stem, kind] of stationStructures) await addStation(stem, kind);
// Thrown and placed explosives: the grenade is a `ShooterWeapon_Projectile`, C4's detonator a placer.
const weapons = "/Game/PrimalEarth/CoreBlueprints/Weapons";
rows.push(await itemRow(`${weapons}/PrimalItem_WeaponC4`, 255, 4));
rows.push(await itemRow(`${weapons}/PrimalItem_WeaponGrenade`, 255, 2));

// Water pipes, taps and crop plots, in the order their item kinds were first handed out.
for (const tier of ["Stone", "Metal"])
  for (const piece of ["Intake", "Straight", "Intersection", "Vertical", "Up"]) await addStation(`Pipes/WaterPipe_${tier}_${piece}`, role.pipe);
for (const stem of ["WaterTap", "WaterTap_Metal"]) await addStation(stem, role.tap);
for (const size of ["Small", "Medium", "Large"]) await addStation(`Wooden/CropPlot${size}_SM`, role.crop);

// Items the farm and the taps need. One the catalog already names by hand keeps its kind.
const catalog = await Bun.file(`${import.meta.dir}/gameplay_rpcs.blood`).text();
const handConst = new Map([...catalog.matchAll(/pub const (ITEM_\w+): u16 = (\d+)u16/g)].map((m) => [m[1], Number(m[2])]));
const handKinds = new Map([...catalog.matchAll(/if kind == (ITEM_\w+) \{[^}]*?"(\/Game\/[^".]+)\./g)].map((m) => [m[2], handConst.get(m[1])!]));
const kindOfPath = new Map<string, number>();
async function farmItem(path: string): Promise<number> {
  const known = kindOfPath.get(path) ?? handKinds.get(path);
  if (known) return known;
  const row = await itemRow(path);
  kindOfPath.set(path, first + rows.length);
  rows.push(row);
  return first + rows.length - 1;
}
const consumables = "/Game/PrimalEarth/CoreBlueprints/Items/Consumables";
const containers: [number, number][] = [];
for (const name of ["PrimalItemConsumable_WaterskinCraftable", "PrimalItemConsumable_CanteenCraftable", "PrimalItemConsumable_WaterJarCraftable"]) {
  const path = `${consumables}/${name}`;
  containers.push([await farmItem(path), stat(await dump(path), 2) || 100]);
}
await farmItem(`${consumables}/PrimalItemConsumable_Fertilizer_Compost`);
type Seed = { kind: number; thresholds: number[]; give: [number, number][]; rates: number[]; maxFruits: number };
const seeds: Seed[] = [];
const seedFiles = [...new Bun.Glob("PrimalItemConsumable_Seed_*.uasset").scanSync(`${content}/${consumables.replace("/Game/", "")}/Seeds`)]
  .filter((f) => !/SpeedHack|_Base|_Test/.test(f)).sort();
for (const file of seedFiles) {
  const path = `${consumables}/Seeds/${file.replace(".uasset", "")}`;
  const text = await dump(path);
  const give: [number, number][] = [];
  const weights = value(text, "CropPhasesData[3].StageReachedItemsToGiveWeights")?.match(/[0-9.]+/g)?.map(Number) ?? [];
  for (let i = 0; ; i++) {
    const raw = value(text, `CropPhasesData[3].StageReachedItemsToGive[${i}]`);
    if (!raw) break;
    // A class in this same package prints as its bare name.
    const out = objectPath(raw) ?? (raw.startsWith(`${path.split("/").pop()}_C `) ? path : undefined);
    if (!out || weights[i] === undefined) throw new Error(`${path}: unreadable fruit ${i}: ${raw}`);
    give.push([await farmItem(out), weights[i]]);
  }
  const num = (key: string) => {
    const v = value(text, key);
    if (v === undefined) throw new Error(`${path} cooks no ${key}`);
    return Number(v);
  };
  // Plant Species X grows a turret structure rather than fruit.
  if (!give.length) { skipped.push(path.split("/").pop()!); continue; }
  if (give.length > 2) throw new Error(`${path} gives ${give.length} fruit kinds; CookedSeed holds two`);
  seeds.push({
    kind: await farmItem(path),
    thresholds: [0, 1, 2, 3].map((i) => num(`CropPhasesData[${i}].NextStageFertilizerCacheThreshold`)),
    give,
    rates: ["CropGrowingFertilizerConsumptionRate", "CropMaxFruitFertilizerConsumptionRate", "CropGrowingWaterConsumptionRate", "CropMaxFruitWaterConsumptionRate", "CropNoFertilizerOrWaterCacheReductionRate"].map(num),
    maxFruits: num("CropMaxFruits"),
  });
}

// What TheIsland's supply and artifact crates give: every class their cooked loot sets name that the
// catalog lacks, appended last so earlier item kinds keep their numbers.
const drops = await $`openark-cli asset dump ${content}/Maps/TheIslandSubMaps/PersistentGameplaySublevel_SupplyDrops.umap`.text();
const classRefs = (text: string, pattern: RegExp) =>
  [...text.matchAll(pattern)].flatMap((m) => [...m[0].matchAll(/'(\/Game\/[^.']+)\./g)].map((n) => n[1]));
const lootSets = new Set<string>(), lootItems = new Set<string>();
const readLoot = (text: string) => {
  for (const item of classRefs(text, /^ +(\S+\.)?Items(\[\d+\])? = .*$/gm)) lootItems.add(item);
  for (const set of classRefs(text, /^ +(\S+\.)?(ItemSetOverride|ItemSetsOverride) = .*$/gm)) lootSets.add(set);
};
for (const crate of new Set(classRefs(drops, /CrateTemplate=[^,)]*/g))) readLoot(await dump(crate));
// A set can override through another set; the iterator also visits what is added while it runs.
for (const set of lootSets) readLoot(await dump(set));
if (!lootItems.size) throw new Error("no crate loot read");
// Items another table of `item_spec` already names (saddles, resources, the hand-written rows).
const cataloged = new Set<string>();
for (const file of new Bun.Glob("*.blood").scanSync(import.meta.dir)) {
  if (file === "gear_items.blood" || file.includes("test")) continue;
  for (const line of (await Bun.file(`${import.meta.dir}/${file}`).text()).split("\n"))
    if (/blueprint_path|_item_spec\(|^ +"\/Game\//.test(line))
      for (const m of line.matchAll(/"(\/Game\/[^".]+)\./g)) cataloged.add(m[1].toLowerCase());
}
for (const path of [...lootItems].sort()) {
  if (handWritten.has(path.split("/").pop()!) || cataloged.has(path.toLowerCase()) || handKinds.has(path) || kindOfPath.has(path) || rows.some((r) => r.path.startsWith(`${path}.`))) continue;
  const text = await dump(path);
  const stem = path.split("/").pop()!;
  const row = await itemRow(path);
  if (stem.startsWith("PrimalItemArmor_")) {
    const slot = slots.indexOf(value(text, "MyEquipmentType")?.match(/::(\w+)/)?.[1] ?? "Hat");
    const armor = stat(text, 1);
    // Diving gear has no armor rating; the buff it gives while worn is why it is put on.
    if (slot >= 0 && (armor > 0 || value(text, "EquippedBuff"))) Object.assign(row, { slot, armor, hypo: stat(text, 5), hyper: stat(text, 7) });
  }
  rows.push(row);
}

// Appended after the loot items so every earlier item and structure kind keeps its number.
await addStation("StorageBox_IndustrialGrinder", role.craft);
// What the grinder gives back in place of a recipe's resource.
const grinder = await dump("/Game/PrimalEarth/Structures/StorageBox_IndustrialGrinder");
for (const path of classRefs(grinder, /^ +GrindGiveItemTo\[\d+\] = .*$/gm))
  if (!cataloged.has(path.toLowerCase()) && !handKinds.has(path) && !rows.some((r) => r.path.startsWith(`${path}.`))) await farmItem(path);

// The compost bin and the dung it turns into fertilizer.
await addStation("CompostBin", role.craft);
for (const size of ["Small", "Medium", "Large", "Massive"]) await farmItem(`${consumables}/PrimalItemConsumable_DinoPoop${size}`);

// Greenhouse building pieces. Their collision is boxed like the other tiers' pieces, so the cooked
// placement probe is replaced by that box.
for (const [stem, kind, half] of [
  ["Wall", role.wall, [18, 150, 125]], ["Ceiling", role.ceiling, [150, 150, 15]],
  ["Doorframe", role.doorframe, [18, 150, 125]], ["Door", role.door, [14, 75, 105]],
] as [string, number, number[]][]) {
  await addStation(`Greenhouse_Modular/Greenhouse_${stem}`, kind);
  stations[stations.length - 1].half = half;
}
// Roofs, sloped walls, window walls and windows, boxed on the same grid (a sloped wall as a whole
// wall). A window closes a window wall the way a door closes a doorframe.
for (const [stem, kind, half] of [
  ["Greenhouse_Modular/Greenhouse_Roof", role.ceiling, [150, 150, 15]],
  ["Greenhouse_Modular/Greenhouse_Sloped_Wall_Left", role.wall, [18, 150, 125]],
  ["Greenhouse_Modular/Greenhouse_Sloped_Wall_Right", role.wall, [18, 150, 125]],
  ["Greenhouse_Modular/Greenhouse_Window", role.window, [14, 75, 50]],
  ["Wooden/WindowWall_Wood_SM_New", role.windowWall, [18, 150, 125]], ["Wooden/Window_Wood_BP", role.window, [14, 75, 50]],
  ["Stone/WallWindow/WindowWall_Stone", role.windowWall, [18, 150, 125]], ["Stone/Stone_Window/Window_Stone_BP", role.window, [14, 75, 50]],
  ["Metal/WindowWall_Metal", role.windowWall, [18, 150, 125]], ["Metal/Window_Metal_BP", role.window, [14, 75, 50]],
] as [string, number, number[]][]) {
  await addStation(stem, kind);
  stations[stations.length - 1].half = half;
}
// Every tier's roof and sloped walls (the greenhouse roof's engram needs the stone roof).
const roofs = "/Game/PrimalEarth/CoreBlueprints/Items/Structures/Roofs";
for (const tier of ["Thatch", "Wood", "Stone", "Metal"])
  for (const [piece, kind, half] of [
    ["Roof", role.ceiling, [150, 150, 15]], ["Wall_Sloped_Left", role.wall, [18, 150, 125]], ["Wall_Sloped_Right", role.wall, [18, 150, 125]],
  ] as [string, number, number[]][]) {
    await addStation(`${roofs}/${tier}/${tier}${piece}_SM`, kind);
    stations[stations.length - 1].half = half;
  }

// What a survivor leaves behind (`PlayerPawnTest` `PoopItemClass`).
await farmItem(`${consumables}/PrimalItemConsumable_HumanPoop`);

// Scorched Earth's fuelled weapons and the flamethrower's own ammunition.
const scorched = "/Game/ScorchedEarth";
rows.push(await itemRow(`${scorched}/WeaponChainsaw/PrimalItem_ChainSaw`, 255, 5));
rows.push(await itemRow(`${scorched}/WeaponFlamethrower/PrimalItem_WeapFlamethrower`, 255, 6));
await farmItem(`${scorched}/WeaponFlamethrower/PrimalItemAmmo_Flamethrower`);

// Turrets a survivor sits in, and what they are loaded with.
for (const stem of ["BallistaBaseBP", "Catapult", "Minigun", "Rocket"]) await addStation(`BuildingBases/StructureTurret${stem}`, role.manned);
for (const ammo of [
  `${weapons}/PrimalItemAmmo_BallistaArrow`, `${weapons}/PrimalItemAmmo_ChainBola`, `${weapons}/PrimalItemAmmo_Boulder`,
  "/Game/Genesis2/Weapons/FireBoulder/PrimalItemAmmo_Boulder_Fire", `${weapons}/PrimalItemAmmo_AdvancedRifleBullet`, `${weapons}/PrimalItemAmmo_Rocket`,
]) if (!rows.some((r) => r.path.startsWith(`${ammo}.`)) && !handKinds.has(ammo)) await farmItem(ammo);

// Tools held in the hand that fire nothing (family 8): every other item that cooks a `WeaponTemplate`.
for (const item of items.filter((i) => i.stem.startsWith("PrimalItem_Weapon") && !handWritten.has(i.stem)))
  if (!handKinds.has(item.path) && !rows.some((r) => r.path.startsWith(`${item.path}.`)) && objectPath(value(await dump(item.path), "WeaponTemplate")))
    await farmItem(item.path);
for (const row of rows) {
  if (row.family || row.slot !== 255) continue;
  const weapon = objectPath(value(await dump(row.path.split(".")[0]), "WeaponTemplate"));
  if (weapon) Object.assign(row, { family: 8, melee: Number(value(await dump(weapon), "MeleeDamageAmount") ?? 0) });
}

// Everything a cooked harvesting component hands out, so no yield is dropped.
for (const file of [...new Bun.Glob("*.uasset").scanSync(`${content}/PrimalEarth/CoreBlueprints/HarvestComponents`)].sort()) {
  const text = await dump(`/Game/PrimalEarth/CoreBlueprints/HarvestComponents/${file.replace(".uasset", "")}`);
  for (const path of classRefs(text, /^ +(Base)?HarvestResourceEntries\[\d+\]\.ResourceItem = .*$/gm))
    if (!cataloged.has(path.toLowerCase()) && !handKinds.has(path) && !rows.some((r) => r.path.startsWith(`${path}.`))) await farmItem(path);
}

// Every item skin the cooked game data names, so a server can hand them out and they can be worn.
const gameData = await dump("/Game/PrimalEarth/CoreBlueprints/COREMEDIA_PrimalGameData_BP");
for (const path of [...new Set([...gameData.matchAll(/'(\/Game\/[^.']*\/PrimalItem_?Skin[^.']*)\./g)].map((m) => m[1]))].sort())
  if (!cataloged.has(path.toLowerCase()) && !handKinds.has(path) && !rows.some((r) => r.path.startsWith(`${path}.`))) await farmItem(path);

// The dyes of `MasterDyeList` in order, and the `ItemColorID` each one is: its place in the game
// data's `MasterItemList`, plus one.
const listed = (text: string, key: string) =>
  [...text.matchAll(new RegExp(`^ +${key}\\[(\\d+)\\] = \\S+'(/Game/[^.']+)\\.`, "gm"))].map((m) => [Number(m[1]), m[2]] as const);
const itemColors = new Map(listed(await dump("/Game/PrimalEarth/CoreBlueprints/BASE_PrimalGameData_BP"), "MasterItemList").map(([i, p]) => [p.toLowerCase(), i + 1]));
const dyes: [number, number][] = [];
for (const [, path] of [...new Map(listed(gameData, "MasterDyeList").map((d) => [d[0], d])).values()].sort((a, b) => a[0] - b[0])) {
  const color = itemColors.get(path.toLowerCase());
  if (!color) throw new Error(`dye not in MasterItemList: ${path}`);
  dyes.push([await farmItem(path), color]);
}
if (dyes.length === 0 || dyes.length > 31) throw new Error(`cannot keep ${dyes.length} dyes in five bits`);

// The metal tier: the thatch, wood and stone pieces are written by hand in structures.blood.
for (const [stem, kind, half] of [
  ["Metal/Floor_Metal", role.foundation, [150, 150, 40]], ["Metal/Wall_Metal", role.wall, [18, 150, 125]],
  ["Metal/Ceiling_Metal", role.ceiling, [150, 150, 15]], ["Metal/Doorframe_Metal", role.doorframe, [18, 150, 125]],
  ["Metal/Door_Metal", role.door, [14, 75, 105]],
] as [string, number, number[]][]) {
  await addStation(stem, kind);
  stations[stations.length - 1].half = half;
}

// The Tek tier shares the other tiers' grid boxes.
for (const [stem, kind, half] of [
  ["Floor_Tek", role.foundation, [150, 150, 40]], ["Wall_Tek", role.wall, [18, 150, 125]],
  ["Ceiling_Tek", role.ceiling, [150, 150, 15]], ["Doorframe_Tek", role.doorframe, [18, 150, 125]],
  ["Door_Tek", role.door, [14, 75, 105]], ["WindowWall_Tek", role.windowWall, [18, 150, 125]],
  ["Window_Tek", role.window, [14, 75, 50]], ["TekRoof_SM", role.ceiling, [150, 150, 15]],
  ["TekWall_Sloped_Left_SM", role.wall, [18, 150, 125]], ["TekWall_Sloped_Right_SM", role.wall, [18, 150, 125]],
] as [string, number, number[]][]) {
  await addStation(`TekTier/${stem}`, kind);
  stations[stations.length - 1].half = half;
}

const vector = (s: string) => ["X", "Y", "Z"].map((k) => Number(s.match(new RegExp(`${k}=(-?[0-9.e+-]+)`))?.[1] ?? 0));
/** A mesh's simple collision as a box in its own space. */
async function collisionBox(mesh: string): Promise<{ low: number[]; high: number[] }> {
  const text = await dump(mesh);
  const low = [Infinity, Infinity, Infinity];
  const high = [-Infinity, -Infinity, -Infinity];
  const include = (mid: number[], half: number[]) => {
    for (let i = 0; i < 3; i++) {
      low[i] = Math.min(low[i], mid[i] - half[i]);
      high[i] = Math.max(high[i], mid[i] + half[i]);
    }
  };
  for (const m of text.matchAll(/Center=Vector\(([^)]*)\), Orientation=Quat\(([^)]*)\), X=([0-9.e+-]+), Y=([0-9.e+-]+), Z=([0-9.e+-]+)/g)) {
    const [x, y, z] = vector(m[2]);
    const w = Number(m[2].match(/W=(-?[0-9.e+-]+)/)?.[1] ?? 1);
    const turn = [
      [1 - 2 * (y * y + z * z), 2 * (x * y - z * w), 2 * (x * z + y * w)],
      [2 * (x * y + z * w), 1 - 2 * (x * x + z * z), 2 * (y * z - x * w)],
      [2 * (x * z - y * w), 2 * (y * z + x * w), 1 - 2 * (x * x + y * y)],
    ];
    const size = [m[3], m[4], m[5]].map(Number);
    include(vector(m[1]), turn.map((row) => row.reduce((sum, r, j) => sum + (Math.abs(r) * size[j]) / 2, 0)));
  }
  for (const m of text.matchAll(/ElemBox ?= ?Box\(Min=Vector\(([^)]*)\), Max=Vector\(([^)]*)\)[^\n]*(?:\n[^\n]*?Transform ?= ?Transform\(([^\n]*))?/g)) {
    const [min, max] = [vector(m[1]), vector(m[2])];
    const scale = m[3]?.match(/Scale3D=Vector\(([^)]*)\)/);
    const move = m[3]?.match(/Translation=Vector\(([^)]*)\)/);
    const s = scale ? vector(scale[1]) : [1, 1, 1];
    const t = move ? vector(move[1]) : [0, 0, 0];
    include(min.map((v, i) => ((v + max[i]) / 2) * s[i] + t[i]), min.map((v, i) => (Math.abs(max[i] - v) / 2) * Math.abs(s[i])));
  }
  if (!Number.isFinite(low[0])) throw new Error(`${mesh} cooks no box or convex collision`);
  return { low, high };
}

/** `p` scaled, turned by a cooked `FRotator` as `FRotationMatrix` does, then moved: one component. */
const place = (p: number[], c?: Record<string, string | undefined>) => {
  if (!c) return p;
  const scale = c.RelativeScale3D ? vector(c.RelativeScale3D) : [1, 1, 1];
  const at = c.RelativeLocation ? vector(c.RelativeLocation) : [0, 0, 0];
  const [pitch, yaw, roll] = ["Pitch", "Yaw", "Roll"].map((k) => (Number(c.RelativeRotation?.match(new RegExp(`${k}=(-?[0-9.e+-]+)`))?.[1] ?? 0) * Math.PI) / 180);
  const [sp, cp, sy, cy, sr, cr] = [Math.sin(pitch), Math.cos(pitch), Math.sin(yaw), Math.cos(yaw), Math.sin(roll), Math.cos(roll)];
  const axes = [
    [cp * cy, cp * sy, sp],
    [sr * sp * cy - cr * sy, sr * sp * sy + cr * cy, -sr * cp],
    [-(cr * sp * cy + sr * sy), cy * sr - cr * sp * sy, cr * cp],
  ];
  return at.map((o, i) => o + axes.reduce((sum, axis, j) => sum + axis[i] * p[j] * scale[j], 0));
};

/**
 * A piece's simple-collision box about its actor origin: `StructureMesh`, and a gate's `SecondDoor`,
 * each under the scene component it hangs on.
 */
async function meshBox(path: string): Promise<{ half: number[]; lift: number; centre: number[] }> {
  const blocks = new Map<string, Record<string, string | undefined>>();
  const nodes = new Map<string, string>();
  const keys = ["StaticMesh", "RelativeLocation", "RelativeRotation", "RelativeScale3D", "AttachParent"];
  for (const block of (await dump(path)).split(/^(?=\[)/m)) {
    const name = block.match(/^\[\d+\] (\S+) : /)?.[1];
    if (!name) continue;
    const variable = value(block, "VariableName")?.replaceAll('"', "");
    const template = value(block, "ComponentTemplate")?.split(" ")[0];
    if (variable && template && !nodes.has(variable)) nodes.set(variable, template);
    const own = blocks.get(name) ?? {};
    for (const key of keys) own[key] ??= value(block, key);
    blocks.set(name, own);
  }
  const low = [Infinity, Infinity, Infinity];
  const high = [-Infinity, -Infinity, -Infinity];
  const main = blocks.get("StructureMesh");
  const parts = [{ mesh: main, root: blocks.get(main?.AttachParent?.split(" ")[0] ?? "") }];
  if (nodes.has("SecondDoor")) parts.push({ mesh: blocks.get(nodes.get("SecondDoor")!), root: blocks.get(nodes.get("SecondDoorTransform") ?? "") });
  for (const { mesh, root } of parts) {
    const asset = objectPath(mesh?.StaticMesh);
    if (!asset) throw new Error(`${path} cooks no StructureMesh`);
    const box = await collisionBox(asset);
    for (let corner = 0; corner < 8; corner++) {
      const local = [0, 1, 2].map((i) => (corner & (1 << i) ? box.high[i] : box.low[i]));
      const point = place(place(local, mesh), root);
      for (let i = 0; i < 3; i++) {
        low[i] = Math.min(low[i], point[i]);
        high[i] = Math.max(high[i], point[i]);
      }
    }
  }
  const centre = low.map((v, i) => (v + high[i]) / 2);
  return { half: low.map((v, i) => (high[i] - v) / 2), lift: centre[2], centre };
}

// Every other building piece, each boxed by its own cooked collision.
const pieces: [string, number][] = [
  ...["Pillar_Wood_SM_New", "Ramp_Wood_SM_New", "LadderBP", "Ladder_Rope", "GateFrame_Wood_SM", "FenceFoundation_Wood_SM", "Railing_Wood"]
    .map((p): [string, number] => [`Wooden/${p}`, role.fixture]),
  ["Wooden/Gate_SM", role.door], ["Wooden/Ceiling_Doorway_Wood_SM_New", role.hatchframe], ["Wooden/Ceiling_Door_Wood_SM_New", role.door],
  ...["Stone_Pillar/Pillar_Stone", "Stone_GateFrame/GateFrame_Stone", "Stone_GateFrame/GateFrame_Stone_Large", "FenceFoundation_Stone", "Railing_Stone"]
    .map((p): [string, number] => [`Stone/${p}`, role.fixture]),
  ["Stone/Stone_GateDoor/Gate_Stone", role.door], ["Stone/Stone_GateDoor/Gate_Stone_Large", role.door],
  ["Stone/Stone_CeilingDoorway/Ceiling_Doorway_Stone", role.hatchframe], ["Stone/Stone_CeilingDoor/Ceiling_Door_Stone_SM", role.door],
  ...["Pillar_Metal", "Ramp_Metal", "Ladder_Metal", "GateFrame_Metal", "GateFrame_Large_Metal", "FenceFoundation_Metal", "Railing_Metal", "Beam_Metal"]
    .map((p): [string, number] => [`Metal/${p}`, role.fixture]),
  ["Metal/Gate_Metal", role.door], ["Metal/Gate_Large_Metal", role.door],
  ["Metal/Ceiling_Doorway_Metal", role.hatchframe], ["Metal/Ceiling_Door_Metal", role.door],
  ...["Pillar_Tek", "Ramp_Tek", "Ladder_Tek", "GateFrame_Tek", "GateFrame_Large_Tek", "FenceFoundation_Tek", "Railing_Tek", "Beam_Tek"]
    .map((p): [string, number] => [`TekTier/${p}`, role.fixture]),
  ["TekTier/Gate_Tek", role.door], ["TekTier/Gate_Large_Tek", role.door],
  ["TekTier/Ceiling_Doorway_Tek", role.hatchframe], ["TekTier/Ceiling_Door_Tek", role.door],
  ...["Small_Wood", "Large_Wood", "Wall_Wood", "Small_Metal", "Large_Metal", "Wall_Metal"].map((p): [string, number] => [`Sign_${p}`, role.fixture]),
  ["StandingTorch", role.craft], ["WallTorch", role.craft],
];
for (const [stem, kind] of pieces) {
  await addStation(stem, kind);
  const { half, lift } = await meshBox(`/Game/PrimalEarth/Structures/${stem}`);
  Object.assign(stations[stations.length - 1], { half, lift, boxed: true });
}
// Stairs cook no simple collision: boxed as a wall-height cell of the grid.
for (const stem of ["BuildingBases/StairSM_Wood", "BuildingBases/StairSM_Stone", "BuildingBases/StairSM_Metal", "TekTier/StairSM_Tek"]) {
  await addStation(stem, role.fixture);
  stations[stations.length - 1].half = [150, 150, 125];
}
// Triangle floors, ceilings and roofs.
const plus = "/Game/PrimalEarth/StructuresPlus/Structures";
for (const [folder, stem, tiers, kind] of [
  ["Foundations/Triangle", "BP_TriFoundation", ["Wood", "Stone", "Metal", "Tek"], role.triFoundation],
  ["Ceilings/Triangle", "BP_TriCeiling", ["Wood", "Stone", "Metal", "Tek", "Greenhouse"], role.triCeiling],
  ["Roofs_Tri", "BP_TriRoof", ["Wood", "Stone", "Metal", "Tek", "Greenhouse"], role.triCeiling],
] as [string, string, string[], number][]) {
  for (const tier of tiers) {
    const path = `${plus}/${folder}/${tier}/${stem}_${tier}`;
    await addStation(path, kind);
    const { half, lift } = await meshBox(path);
    Object.assign(stations[stations.length - 1], { half, lift, boxed: true });
  }
}
// The boss fights: the tributes The Island adds to its obelisks, what they cost, what their bosses
// give on death, and what any creature's corpse can hold (bosses' Element, apex trophies).
const catalogue = async (path: string) => {
  if (!cataloged.has(path.toLowerCase()) && !handKinds.has(path) && !rows.some((r) => r.path.startsWith(`${path}.`))) await farmItem(path);
};
const island = await $`openark-cli asset dump ${content}/Maps/TheIslandSubMaps/TheIsland.umap`.text();
const tributes = new Set(classRefs(island, /^ +InventoryComponentAppends\[\d+\]\.AddItems\[\d+\] = .*$/gm));
if (!tributes.size) throw new Error("no obelisk tributes read");
for (const tribute of [...tributes].sort()) {
  const text = await dump(tribute);
  await catalogue(tribute);
  for (const path of classRefs(text, /^ +\S+\.ResourceItemType = .*$/gm)) await catalogue(path);
  const teleporter = objectPath(value(text, "CraftingActorToSpawn"));
  const boss = teleporter && objectPath(value(await dump(teleporter), "OverrideBossClass"));
  if (!boss) throw new Error(`${tribute} summons nothing`);
  for (const path of classRefs(await dump(boss), /^ +DeathGive(Item|Engram)Classes(\[\d+\])? = .*$/gm)) await catalogue(path);
}
for (const file of [...new Bun.Glob("DinoDropInventoryComponent_*.uasset").scanSync(`${content}/PrimalEarth/CoreBlueprints/Inventories`)].sort()) {
  const text = await dump(`/Game/PrimalEarth/CoreBlueprints/Inventories/${file.replace(".uasset", "")}`);
  for (const path of classRefs(text, /^ +(\S+\.)?Items(\[\d+\])? = .*$/gm)) await catalogue(path);
}

// The rest of the engram list that the storage, crafting, door and building roles already serve.
// Appended last, so earlier item and structure kinds keep their numbers.
const structuresPlus = "/Game/PrimalEarth/StructuresPlus";
const later: [string, number][] = [
  ...["StorageBox_ChemBench", "Grill", "IndustrialForge", "IndustrialCookingPot", "BeerBarrel", "Fireplace", "FeedingTrough", "Bookshelf", "StorageBox_Huge",
    "BuildingBases/TreeSapTap_SM", "TrophyBaseBP", "TrophyWallBP", "Electric/LampPostOmni", "Electric/TekLight"].map((p): [string, number] => [p, role.craft]),
  ...["Wood", "Stone", "Metal", "Greenhouse", "Adobe"].flatMap((tier): [string, number][] => [
    [`${structuresPlus}/Structures/Doorframes_Double/${tier}/BP_DoubleDoorframe_${tier}`, role.doorframe],
    [`${structuresPlus}/Doors/Doors_Double/${tier}/BP_DoubleDoor_${tier}`, role.door],
  ]),
  ["SM_StoneCeilingDoorWay_Giant_BP", role.hatchframe], ["SM_StoneCeilingDoorGiant_BP", role.door],
  ["SM_MetalCeilingDoorWay_Giant_BP", role.hatchframe], ["SM_MetalCeilingDoorGiant_BP", role.door],
  ["BuildingBases/Cage_Wood", role.door],
  ...["Wood", "Stone", "Metal"].map((tier): [string, number] => [`${structuresPlus}/Structures/Walls_L/${tier}/BP_LargeWall_${tier}`, role.wall]),
  ...["Wood", "Stone", "Metal"].map((tier): [string, number] => [`${structuresPlus}/Structures/FenceSupports/${tier}/BP_FenceSupport_${tier}`, role.fixture]),
  ...["Wooden/SpikeWall_Wood", "Wooden/SpikeWall", "Flag_SM", "Flag_SM_Single", "WoodTable", "Furniture/StructureBP_Gravestone", "BuildingBases/Sign_PaintingCanvas",
    "BuildingBases/Sign_WarMap", "BuildingBases/TreePlatform_Wood_SM", "BuildingBases/TreePlatform_Metal_SM"].map((p): [string, number] => [p, role.fixture]),
];
for (const [stem, kind] of later) {
  await addStation(stem, kind);
  if (kind === role.craft) continue;
  const station = stations[stations.length - 1];
  // A mesh that cooks no collision keeps the piece's cooked encroachment box.
  const box = await meshBox(station.path.split(".")[0]).catch((e: Error) => {
    if (!e.message.includes("cooks no")) throw e;
    skipped.push(`${station.className}:unboxed`);
  });
  if (box) Object.assign(station, { half: box.half, lift: box.lift, boxed: true });
}

// Every other thing an engram teaches, and what it takes to make, so no craft list names an item the
// catalog lacks. Structures wait for their placement behaviour.
const taught = classRefs(await dump("/Game/PrimalEarth/CoreBlueprints/BASE_PrimalGameData_BP"), /^ +EngramBlueprintClasses\[\d+\] = .*$/gm);
await Promise.all(taught.map((e) => dump(e)));
for (const engram of [...new Set(taught)].sort()) {
  const item = objectPath(value(await dump(engram), "BluePrintEntry"));
  if (!item?.startsWith("/Game/PrimalEarth/") || item.includes("PrimalItemStructure_")) continue;
  await catalogue(item);
  for (const path of classRefs(await dump(item), /^ +\S+\.ResourceItemType = .*$/gm)) await catalogue(path);
}

// The unfertilized eggs tames lay or leave with their dung. Dung sizes are already listed.
const testDir = "/Game/PrimalEarth/Test";
for (const file of readdirSync(`${content}/PrimalEarth/Test`).sort()) {
  const stem = file.replace(/\.uasset$/, "");
  if (file.endsWith(".uasset") && stem.startsWith("PrimalItemConsumable_Egg_") && !stem.includes("Fertilized")) await catalogue(`${testDir}/${stem}`);
}
// Fertilized eggs, which are picked up and carried to incubate. Appended after the plain ones.
for (const file of readdirSync(`${content}/PrimalEarth/Test`).sort()) {
  const stem = file.replace(/\.uasset$/, "");
  if (file.endsWith(".uasset") && stem.startsWith("PrimalItemConsumable_Egg_") && stem.includes("Fertilized")) await catalogue(`${testDir}/${stem}`);
}

// What each door, window, gate and trapdoor covers when closed, about its hinge-side origin.
// Everything a placed container can make (the cooked `DefaultInventoryItems` of its component),
// then what those recipes ask for.
const containerItems = new Set<string>();
for (const station of stations)
  for (const path of classRefs(await dump(station.path.split(".")[0]), /^ +DefaultInventoryItems\[\d+\] = .*$/gm)) containerItems.add(path);
for (const path of [...containerItems].sort()) await catalogue(path);
const asked = new Set<string>();
for (const item of containerItems)
  for (const path of classRefs(await dump(item), /^ +BaseCraftingResourceRequirements\[\d+\]\.ResourceItemType = .*$/gm)) asked.add(path);
// A class other items derive from stands for any of them (subclass matching), not an item of its own.
const baseClasses = new Set<string>();
for (const path of [...rows.map((r) => r.path.split(".")[0]), ...handKinds.keys()])
  for (let depth = 0, at = path; depth < 12; depth++) {
    const parent = (await dump(at)).match(/parent=(\S+)/)?.[1];
    if (!parent || parent.startsWith("/Script/")) break;
    baseClasses.add((at = parent.split(".")[0]));
  }
for (const path of [...asked].sort()) { if (baseClasses.has(path)) console.log("family", path.split("/").pop()); else await catalogue(path); }
const handDoors = [...(await Bun.file(`${import.meta.dir}/structures.blood`).text()).matchAll(/blueprint_path: "(\/Game\/[^".]+)\.(\w+_C)"/g)]
  .filter((m) => /Door/.test(m[2]) && !/Doorframe/.test(m[2]))
  .map((m) => ({ className: m[2], path: m[1] }));
const doorBoxes: string[] = [];
for (const door of [...handDoors, ...stations.filter((s) => s.role === role.door || s.role === role.window).map((s) => ({ className: s.className, path: s.path.split(".")[0] }))]) {
  const box = await meshBox(door.path).catch((e: Error) => {
    if (!e.message.includes("cooks no")) throw e;
  });
  if (!box) continue;
  const { half, centre } = box;
  doorBoxes.push(`    if class_name == "${door.className}" { return .Some(DoorBox { at: Vec3.new(${centre.map((n) => `${n.toFixed(2)}f32`).join(", ")}), half: Vec3.new(${half.map((n) => `${n.toFixed(2)}f32`).join(", ")}) }) }`);
}

// How many characters each sign keeps.
const signChars: string[] = [];
for (const station of stations) {
  const limit = value(await dump(station.path.split(".")[0]), "MaxNumberofCharacters");
  if (limit) signChars.push(`    if class_name == "${station.className}" { return .Some(${Number(limit)}u64) }`);
}

const firstStation = 28; // after STRUCT_SLEEPING_BAG
const f32 = (n: number) => `${n.toFixed(2)}f32`;
const out = `/// @generated by gen-gear.ts from the cooked armor, firearm and ammunition Blueprints; do not edit.
namespace blood_ark_server

pub const ITEM_COOKED_GEAR_FIRST: u16 = ${first}u16
pub const ITEM_COOKED_GEAR_LAST: u16 = ${first + rows.length - 1}u16

/// One cooked item: \`slot\` is its \`EPrimalEquipmentType\` (255 for none), \`family\` 1 for a
/// \`ShooterWeapon_Instant\` gun, 2 for a \`ShooterWeapon_Projectile\` launcher, 3 for a \`PrimalWeaponBow\`, 8 for a tool only held, then the base armor, durability and insulation stats.
pub struct CookedGear {
    pub blueprint_path: str
    pub weight: f32
    pub max_stack: u32
    pub slot: u8
    pub family: u8
    pub armor: f32
    pub durability: f32
    pub hypothermal: f32
    pub hyperthermal: f32
    /// A held tool's \`MeleeDamageAmount\`.
    pub melee: f32
}

/// @derived ShooterGame/Content PrimalItemArmor_*, PrimalItem_Weapon*, PrimalItemAmmo_* BaseItemWeight, MaxItemQuantity, MyEquipmentType, ItemStatInfos[1, 2, 5, 7]
pub fn cooked_gear(kind: u16) -> Option<CookedGear> {
${rows.map((r, i) => `    if kind == ${first + i}u16 { return .Some(CookedGear { blueprint_path: "${r.path}", weight: ${f32(r.weight)}, max_stack: ${r.stack}u32, slot: ${r.slot}u8, family: ${r.family}u8, armor: ${f32(r.armor)}, durability: ${f32(r.durability)}, hypothermal: ${f32(r.hypo)}, hyperthermal: ${f32(r.hyper)}, melee: ${f32(r.melee ?? 0)} }) }`).join("\n")}
    .None
}

pub const STRUCT_COOKED_STATION_FIRST: u16 = ${firstStation}u16
pub const STRUCT_COOKED_STATION_LAST: u16 = ${firstStation + stations.length - 1}u16

/// A dye item's number (its \`MasterDyeList\` place plus one), 0 for anything else.
/// @derived ShooterGame/Content COREMEDIA_PrimalGameData_BP MasterDyeList
pub fn dye_number(kind: u16) -> u32 {
${dyes.map(([k], i) => `    if kind == ${k}u16 { return ${i + 1}u32 }`).join("\n")}
    0u32
}

/// The \`ItemColorID\` of dye number \`dye\`, 0 for none.
/// @derived ShooterGame/Content BASE_PrimalGameData_BP MasterItemList
pub fn dye_color_id(dye: u32) -> u16 {
${dyes.map(([, c], i) => `    if dye == ${i + 1}u32 { return ${c}u16 }`).join("\n")}
    0u16
}

/// @derived ShooterGame/Content BASE_PrimalGameData_BP MasterItemList
pub fn dye_number_of_color(color: u16) -> u32 {
${dyes.map(([, c], i) => `    if color == ${c}u16 { return ${i + 1}u32 }`).join("\n")}
    0u32
}

/// What the server does with a cooked structure beyond placing and damaging it.
pub const ROLE_CRAFT: u8 = 0u8
pub const ROLE_GENERATOR: u8 = 1u8
pub const ROLE_JUNCTION: u8 = 2u8
pub const ROLE_CABLE: u8 = 3u8
pub const ROLE_DEVICE: u8 = 4u8
pub const ROLE_TURRET: u8 = 5u8
pub const ROLE_EXPLOSIVE: u8 = 6u8
pub const ROLE_PIPE: u8 = 7u8
pub const ROLE_TAP: u8 = 8u8
pub const ROLE_CROP: u8 = 9u8
pub const ROLE_MANNED: u8 = 16u8

/// A water container's full durability, the water it holds.
/// @derived ShooterGame/Content PrimalItemConsumable_{Waterskin,Canteen,WaterJar}Craftable ItemStatInfos[2], bUseInWaterRestoreDurability
pub fn water_container_capacity(kind: u16) -> Option<f32> {
${containers.map(([k, c]) => `    if kind == ${k}u16 { return .Some(${f32(c)}) }`).join("\n")}
    .None
}

/// What one seed does in a crop plot: the fertilizer cache each growth phase ends at (the last is
/// the cost of one fruit), what fruiting gives and how often, the consumption rates and the fruit cap.
pub struct CookedSeed {
    pub threshold0: f32
    pub threshold1: f32
    pub threshold2: f32
    pub fruit_cost: f32
    pub give0: u16
    pub weight0: f32
    pub give1: u16
    pub weight1: f32
    pub grow_fertilizer: f32
    pub full_fertilizer: f32
    pub grow_water: f32
    pub full_water: f32
    pub starve_rate: f32
    pub max_fruits: u32
}

/// @derived ShooterGame/Content PrimalItemConsumable_Seed_* CropPhasesData, Crop*ConsumptionRate, CropNoFertilizerOrWaterCacheReductionRate, CropMaxFruits
pub fn cooked_seed(kind: u16) -> Option<CookedSeed> {
${seeds.map((s) => `    if kind == ${s.kind}u16 { return .Some(CookedSeed { threshold0: ${s.thresholds[0]}.0f32, threshold1: ${s.thresholds[1]}.0f32, threshold2: ${s.thresholds[2]}.0f32, fruit_cost: ${s.thresholds[3]}.0f32, give0: ${s.give[0][0]}u16, weight0: ${s.give[0][1]}f32, give1: ${s.give[1]?.[0] ?? 0}u16, weight1: ${s.give[1]?.[1] ?? 0}f32, grow_fertilizer: ${s.rates[0]}f32, full_fertilizer: ${s.rates[1]}f32, grow_water: ${s.rates[2]}f32, full_water: ${s.rates[3]}f32, starve_rate: ${s.rates[4]}f32, max_fruits: ${s.maxFruits}u32 }) }`.replace(/(\d)f32/g, (_, d) => `${d}f32`)).join("\n")}
    .None
}

/// One cooked structure; extents and health are zero where the Blueprint cooks none.
pub struct CookedStation {
    pub item_kind: u16
    pub role: u8
    pub class_name: str
    pub blueprint_path: str
    pub inventory_component: str
    pub health: f32
    pub half_x: f32
    pub half_y: f32
    pub half_z: f32
    /// Counts toward a crop plot's greenhouse bonus.
    pub greenhouse: bool
    /// Box middle above the actor origin, when \`boxed\`: the half extents and this are the mesh's own.
    pub lift: f32
    pub boxed: bool
    /// Placed against a wall, where the client traced it.
    pub mounted: bool
}

/// A closed door's collision: its box middle from the actor origin, in the actor's heading.
@derive(Copy, Eq, Show)
pub struct DoorBox {
    pub at: Vec3
    pub half: Vec3
}

/// @derived ShooterGame/Content door and gate StructureMesh, SecondDoor component transforms and mesh AggGeom
pub fn cooked_door_box(class_name: str) -> Option<DoorBox> {
${doorBoxes.join("\n")}
    .None
}

/// The characters a sign keeps; none for a piece that is no sign.
/// @derived ShooterGame/Content PrimalEarth/Structures Sign class defaults MaxNumberofCharacters
pub fn cooked_sign_chars(class_name: str) -> Option<u64> {
${signChars.join("\n")}
    .None
}

/// @derived ShooterGame/Content PrimalEarth/Structures class defaults Health, PlacementEncroachmentBoxExtent, ConsumesPrimalItem
pub fn cooked_station(struct_kind: u16) -> Option<CookedStation> {
${stations.map((s, i) => `    if struct_kind == ${firstStation + i}u16 { return .Some(CookedStation { item_kind: ${first + s.item}u16, role: ${s.role}u8, class_name: "${s.className}", blueprint_path: "${s.path}", inventory_component: "${s.component}", health: ${f32(s.health)}, half_x: ${f32(s.half[0])}, half_y: ${f32(s.half[1])}, half_z: ${f32(s.half[2])}, greenhouse: ${s.greenhouse}, lift: ${f32(s.lift)}, boxed: ${s.boxed}, mounted: ${s.mounted} }) }`).join("\n")}
    .None
}
`;
await Bun.write(`${import.meta.dir}/gear_items.blood`, out);

// Item stats and quality tiers, for every catalog item that cooks `bUseItemStats`.
/** `ItemStatInfos[index]` merged down the class chain: a cooked element lists only what it changes. */
async function statInfos(path: string): Promise<{ uses: boolean; infos: Record<string, string>[] }> {
  const infos: Record<string, string>[] = Array.from({ length: 8 }, () => ({}));
  let uses: string | undefined;
  for (let depth = 0, at = path; depth < 12; depth++) {
    const text = await $`openark-cli asset dump ${`${content}/${at.replace("/Game/", "")}.uasset`}`.text();
    uses ??= value(text, "bUseItemStats");
    for (const m of text.matchAll(/^ +ItemStatInfos\[(\d)\] = ItemStatInfo\((.*)\)$/gm))
      for (const field of m[2].matchAll(/(\w+)=([^,()]+)/g)) infos[Number(m[1])][field[1]] ??= field[2];
    const parent = text.match(/parent=(\S+)/)?.[1];
    if (!parent || parent.startsWith("/Script/")) break;
    at = parent.split(".")[0];
  }
  return { uses: uses === "true", infos };
}
/** `UPrimalItem::UPrimalItem`: weight counts as a percent stat; armor's neighbours 0, 3 and 4 display as one. */
const percentNative: Record<number, "bDisplayAsPercent" | "bCalculateAsPercent"> = { 0: "bDisplayAsPercent", 3: "bDisplayAsPercent", 4: "bDisplayAsPercent", 6: "bCalculateAsPercent" };
// The bows, guns and darts named by hand in a file of their own.
const ranged = await Bun.file(`${import.meta.dir}/ranged_items.blood`).text();
const rangedConst = new Map([...ranged.matchAll(/pub const (ITEM_\w+): u16 = (\d+)u16/g)].map((m) => [m[1], Number(m[2])]));
const rangedKinds = new Map([...ranged.matchAll(/if kind == (ITEM_\w+) \{[^}]*?"(\/Game\/[^".]+)\./g)].filter((m) => rangedConst.has(m[1])).map((m) => [m[2], rangedConst.get(m[1])!]));
const statItems: [number, string][] = [
  ...rows.map((r, i): [number, string] => [first + i, r.path.split(".")[0]]),
  ...[...handKinds].map(([path, kind]): [number, string] => [kind, path]),
  ...[...rangedKinds].filter(([path]) => !handKinds.has(path)).map(([path, kind]): [number, string] => [kind, path]),
].sort((a, b) => a[0] - b[0]);
const statBlocks: string[] = [];
const onesLines: string[] = [];
for (const [kind, path] of statItems) {
  if (!(await Bun.file(`${content}/${path.replace("/Game/", "")}.uasset`).exists())) continue;
  const { uses, infos } = await statInfos(path);
  if (!uses) continue;
  const lines: string[] = [];
  let ones = 0;
  infos.forEach((info, stat) => {
    const flag = (name: string) => (info[name] ?? (percentNative[stat] === name ? "true" : "false")) === "true";
    const percent = flag("bCalculateAsPercent") || flag("bDisplayAsPercent");
    if (info.bUsed !== "true") {
      if (percent) ones |= 1 << stat;
      return;
    }
    const n = (name: string, native: number) => Number(info[name] ?? native);
    const base = n("DefaultModifierValue", 0);
    const override = n("RandomizerRangeOverride", 0);
    lines.push(`        if stat == ${stat}u8 { return .Some(StatRule { base: ${f32(base)}, range: ${f32(override < 1 ? base : override)}, power: ${f32(n("TheRandomizerPower", 0.5))}, mult: ${n("RandomizerRangeMultiplier", 0)}f32, scale: ${n("StateModifierScale", 1)}f32, initial: ${f32(n("InitialValueConstant", 0) + (percent ? 1 : 0))}, rating: ${f32(n("RatingValueMultiplier", 1))}, max: ${f32(n("AbsoluteMaxValue", 0))} }) }`);
  });
  if (ones) onesLines.push(`    if kind == ${kind}u16 { return ${ones}u8 }`);
  if (lines.length) statBlocks.push(`    if kind == ${kind}u16 {\n        if stat >= 8u8 { return .None }\n${lines.join("\n")}\n        return .None\n    }`);
}
const tiers = [...(await dump("/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP")).matchAll(/^ +ItemQualityDefinitions\[\d+\]\.QualityRandomMultiplierThreshold = ([0-9.]+)$/gm)].map((m) => f32(Number(m[1])));
if (tiers.length < 2) throw new Error("PrimalGameData cooks no item quality tiers");
const costs = [...(await dump("/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP")).matchAll(/^ +ItemQualityDefinitions\[\d+\]\.CraftingResourceRequirementsMultiplier = ([0-9.]+)$/gm)].map((m) => f32(Number(m[1])));
// `UPrimalItem::UPrimalItem`: ResourceRequirementRatingScale 1, ...RatingIncreasePercentage 0.5, ...IncreaseRatingPower 1.
const craftScales: string[] = [];
for (const [kind, path] of statItems) {
  if (!statBlocks.some((block) => block.startsWith(`    if kind == ${kind}u16 {`))) continue;
  const text = await dump(path);
  const share = Number(value(text, "ResourceRequirementRatingScale") ?? 1) * Number(value(text, "ResourceRequirementRatingIncreasePercentage") ?? 0.5);
  const power = Number(value(text, "ResourceRequirementIncreaseRatingPower") ?? 1);
  if (share !== 0.5 || power !== 1) craftScales.push(`    if kind == ${kind}u16 { return (${share}f32, ${power}f32) }`);
}
await Bun.write(`${import.meta.dir}/item_stats.blood`, `/// @generated by gen-gear.ts from the cooked item Blueprints and PrimalGameData_BP; do not edit.
namespace blood_ark_server

/// One \`FItemStatInfo\`; \`initial\` carries the one a percent stat adds.
/// @derived ShooterGameServer.pdb FItemStatInfo
@derive(Copy, Eq, Show)
pub struct StatRule {
    pub base: f32
    pub range: f32
    pub power: f32
    pub mult: f32
    pub scale: f32
    pub initial: f32
    pub rating: f32
    pub max: f32
}

/// @derived cooked PrimalGameData_BP ItemQualityDefinitions QualityRandomMultiplierThreshold
pub const QUALITY_TIERS: [f32; ${tiers.length}] = [${tiers.join(", ")}]
/// @derived cooked PrimalGameData_BP ItemQualityDefinitions CraftingResourceRequirementsMultiplier
pub const QUALITY_COSTS: [f32; ${costs.length}] = [${costs.join(", ")}]

/// What a blueprint of \`kind\` adds to its cost per point of rating, and the power it raises that to.
/// @derived ShooterGame/Content PrimalItem* ResourceRequirementRatingScale, ...IncreasePercentage, ...RatingPower
pub fn cooked_craft_scale(kind: u16) -> (f32, f32) {
${craftScales.map((l) => l + "\n").join("")}    (0.5f32, 1.0f32)
}

/// The rule of stat \`stat\` on item \`kind\`, when that item uses it.
/// @derived ShooterGame/Content PrimalItem* ItemStatInfos, native defaults from FItemStatInfo::FItemStatInfo
pub fn cooked_item_stat(kind: u16, stat: u8) -> Option<StatRule> {
${statBlocks.join("\n")}
    .None
}

/// The stats a fresh item of \`kind\` stores as one although it does not use them.
/// @derived ShooterGameServer.pdb FItemStatInfo::GetRandomValue (0x00837f10) unused percent stats
pub fn cooked_unused_ones(kind: u16) -> u8 {
${onesLines.map((l) => l + "\n").join("")}    0u8
}
`);
console.log(`${statBlocks.length} items with stats, ${tiers.length} quality tiers`);
console.log(`${rows.filter((r) => r.slot < 5).length} armor, ${rows.filter((r) => r.family === 1).length} guns, ${rows.filter((r) => r.family === 2).length} launchers, ${rows.filter((r) => r.family === 3).length} bows, ${stations.length} structures, ${seeds.length} seeds; skipped: ${skipped.join(" ")}`);
