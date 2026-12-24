// Writes gear_items.blood from the cooked survivor armor, firearm and ammunition Blueprints:
// `bun gen-gear.ts`.
import { $ } from "bun";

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
    d = $`openark asset dump ${`${content}/${path.replace("/Game/", "")}.uasset`} --inherit`.text();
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

type Row = { path: string; weight: number; stack: number; slot: number; family: number; armor: number; durability: number; hypo: number; hyper: number };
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

// Crafting stations: appended after the sorted rows so earlier item kinds keep their numbers.
const stationStructures = ["MortarAndPestle", "StorageBox_AnvilBench", "StorageBox_Fabricator"];
const stations: { item: number; className: string; path: string; component: string; health: number; half: number[] }[] = [];
for (const stem of stationStructures) {
  const path = `/Game/PrimalEarth/Structures/${stem}`;
  const text = await dump(path);
  const item = objectPath(value(text, "ConsumesPrimalItem"))!;
  const itemText = await dump(item);
  const extent = value(text, "PlacementEncroachmentBoxExtent")?.match(/X=([0-9.]+), Y=([0-9.]+), Z=([0-9.]+)/);
  stations.push({
    item: rows.length,
    className: `${stem}_C`,
    path: `${path}.${stem}_C`,
    component: text.match(/variables declared: (\S+)/)![1],
    health: Number(value(text, "Health")),
    half: extent ? extent.slice(1).map(Number) : [0, 0, 0],
  });
  rows.push({
    path: `${item}.${item.split("/").pop()}_C`,
    weight: Number(value(itemText, "BaseItemWeight")),
    stack: Number(value(itemText, "MaxItemQuantity") ?? 1),
    slot: 255, family: 0, armor: 0, durability: 0, hypo: 0, hyper: 0,
  });
}

const first = 197;
const firstStation = 28; // after STRUCT_SLEEPING_BAG
const f32 = (n: number) => `${n.toFixed(2)}f32`;
const out = `/// @generated by gen-gear.ts from the cooked armor, firearm and ammunition Blueprints; do not edit.
namespace blood_ark_server

pub const ITEM_COOKED_GEAR_FIRST: u16 = ${first}u16
pub const ITEM_COOKED_GEAR_LAST: u16 = ${first + rows.length - 1}u16

/// One cooked item: \`slot\` is its \`EPrimalEquipmentType\` (255 for none), \`family\` 1 for a
/// \`ShooterWeapon_Instant\` gun, 2 for a \`ShooterWeapon_Projectile\` launcher, 3 for a \`PrimalWeaponBow\`, then the base armor, durability and insulation stats.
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
}

/// @derived ShooterGame/Content PrimalItemArmor_*, PrimalItem_Weapon*, PrimalItemAmmo_* BaseItemWeight, MaxItemQuantity, MyEquipmentType, ItemStatInfos[1, 2, 5, 7]
pub fn cooked_gear(kind: u16) -> Option<CookedGear> {
${rows.map((r, i) => `    if kind == ${first + i}u16 { return .Some(CookedGear { blueprint_path: "${r.path}", weight: ${f32(r.weight)}, max_stack: ${r.stack}u32, slot: ${r.slot}u8, family: ${r.family}u8, armor: ${f32(r.armor)}, durability: ${f32(r.durability)}, hypothermal: ${f32(r.hypo)}, hyperthermal: ${f32(r.hyper)} }) }`).join("\n")}
    .None
}

pub const STRUCT_COOKED_STATION_FIRST: u16 = ${firstStation}u16
pub const STRUCT_COOKED_STATION_LAST: u16 = ${firstStation + stations.length - 1}u16

/// One cooked crafting station structure; extents are zero where the Blueprint cooks none.
pub struct CookedStation {
    pub item_kind: u16
    pub class_name: str
    pub blueprint_path: str
    pub inventory_component: str
    pub health: f32
    pub half_x: f32
    pub half_y: f32
    pub half_z: f32
}

/// @derived ShooterGame/Content PrimalEarth/Structures MortarAndPestle, StorageBox_AnvilBench, StorageBox_Fabricator Health, PlacementEncroachmentBoxExtent, ConsumesPrimalItem
pub fn cooked_station(struct_kind: u16) -> Option<CookedStation> {
${stations.map((s, i) => `    if struct_kind == ${firstStation + i}u16 { return .Some(CookedStation { item_kind: ${first + s.item}u16, class_name: "${s.className}", blueprint_path: "${s.path}", inventory_component: "${s.component}", health: ${f32(s.health)}, half_x: ${f32(s.half[0])}, half_y: ${f32(s.half[1])}, half_z: ${f32(s.half[2])} }) }`).join("\n")}
    .None
}
`;
await Bun.write(`${import.meta.dir}/gear_items.blood`, out);
console.log(`${rows.filter((r) => r.slot < 5).length} armor, ${rows.filter((r) => r.family === 1).length} guns, ${rows.filter((r) => r.family === 2).length} launchers, ${rows.filter((r) => r.family === 3).length} bows, ${rows.filter((r) => r.slot === 255 && !r.family).length - stations.length} ammo, ${stations.length} crafting stations; skipped armor: ${skipped.join(" ")}`);
