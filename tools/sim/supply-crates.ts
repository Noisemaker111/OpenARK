// Cooked UE4.5 Supply Crate loot table extractor + Monte Carlo drop-rate & quality simulator.
// Mirrors APrimalStructureItemContainer_SupplyCrate::GenerateCrateItems + UPrimalInventoryComponent::GenerateCrateItems.
import path from "node:path";
import {
  type UPropObjRef,
  type UPropStruct,
  type UPropVal,
  resolveCdoChain,
} from "./uasset-props.ts";

export interface CrateItemEntry {
  name: string;
  weight: number;
  items: string[];
  itemWeights: number[];
  minQuantity: number;
  maxQuantity: number;
  quantityPower: number;
  minQuality: number;
  maxQuality: number;
  qualityPower: number;
  forceBlueprint: boolean;
  blueprintChance: number;
  chanceToGive: number;
}

export interface CrateItemSet {
  name: string;
  weight: number;
  minNumItems: number;
  maxNumItems: number;
  numItemsPower: number;
  withoutReplacement: boolean;
  entries: CrateItemEntry[];
}

export interface SupplyCrateSpec {
  name: string;
  blueprintPath: string;
  minItemSets: number;
  maxItemSets: number;
  numItemSetsPower: number;
  setsWithoutReplacement: boolean;
  minQualityMult: number;
  maxQualityMult: number;
  requiredLevel: number;
  itemSets: CrateItemSet[];
}

export interface CrateSimItemStat {
  item: string;
  drops: number;
  dropRatePct: number;
  blueprintRatePct: number;
  avgQuantity: number;
  avgQuality: number;
  p90Quality: number;
}

export interface CrateSimResult {
  crate: string;
  rolls: number;
  lootQualityMult: number;
  seed: number;
  elapsedMs: number;
  avgItemsPerCrate: number;
  uniqueItemsSeen: number;
  items: CrateSimItemStat[];
}

function asNum(v: UPropVal | undefined, fallback: number): number {
  return typeof v === "number" && Number.isFinite(v) ? v : fallback;
}

function asBool(v: UPropVal | undefined, fallback: boolean): boolean {
  return typeof v === "boolean" ? v : fallback;
}

function asObjRef(v: UPropVal | undefined): UPropObjRef | null {
  return v && typeof v === "object" && !Array.isArray(v) && "$ref" in v ? (v as UPropObjRef) : null;
}

function parseEntry(raw: UPropStruct): CrateItemEntry {
  const items: string[] = [];
  if (Array.isArray(raw.Items)) {
    for (const it of raw.Items) {
      const ref = asObjRef(it);
      if (ref?.objectName) items.push(ref.objectName.replace(/_C$/i, ""));
    }
  }
  if (items.length === 0 && Array.isArray(raw.ItemClassStrings)) {
    for (const s of raw.ItemClassStrings) {
      if (typeof s === "string" && s.length > 0) items.push(s);
    }
  }
  const itemWeights = Array.isArray(raw.ItemsWeights)
    ? raw.ItemsWeights.map((w) => asNum(w, 1.0))
    : items.map(() => 1.0);
  while (itemWeights.length < items.length) itemWeights.push(1.0);

  return {
    name: typeof raw.ItemEntryName === "string" ? raw.ItemEntryName : "",
    weight: Math.max(0, asNum(raw.EntryWeight, 1.0)),
    items,
    itemWeights,
    minQuantity: Math.max(1, asNum(raw.MinQuantity, 1)),
    maxQuantity: Math.max(1, asNum(raw.MaxQuantity, 1)),
    quantityPower: asNum(raw.QuantityPower, 1.0),
    minQuality: asNum(raw.MinQuality, 0.0),
    maxQuality: asNum(raw.MaxQuality, 0.0),
    qualityPower: asNum(raw.QualityPower, 1.0),
    forceBlueprint: asBool(raw.bForceBlueprint, false),
    blueprintChance: asNum(raw.ChanceToBeBlueprintOverride, 0.0),
    chanceToGive: asNum(raw.ChanceToActuallyGiveItem, 1.0),
  };
}

function parseItemSet(raw: UPropStruct, contentDir: string, cache: Map<string, never>): CrateItemSet {
  let setStruct = raw;
  const overrideRef = asObjRef(raw.ItemSetOverride);
  if (overrideRef?.packagePath && overrideRef.packagePath.startsWith("/Game/")) {
    const ov = resolveCdoChain(overrideRef.packagePath, contentDir, cache);
    if (ov.properties.ItemSet && typeof ov.properties.ItemSet === "object" && !Array.isArray(ov.properties.ItemSet)) {
      setStruct = ov.properties.ItemSet as UPropStruct;
    }
  }
  const entries: CrateItemEntry[] = [];
  if (Array.isArray(setStruct.ItemEntries)) {
    for (const e of setStruct.ItemEntries) {
      if (e && typeof e === "object" && !Array.isArray(e)) {
        const parsed = parseEntry(e as UPropStruct);
        if (parsed.items.length > 0 && parsed.weight > 0) entries.push(parsed);
      }
    }
  }
  return {
    name: typeof setStruct.SetName === "string" && setStruct.SetName ? setStruct.SetName : (overrideRef?.objectName ?? ""),
    weight: Math.max(0, asNum(raw.SetWeight, asNum(setStruct.SetWeight, 1.0))),
    minNumItems: Math.max(0, asNum(raw.MinNumItems, asNum(setStruct.MinNumItems, 1))),
    maxNumItems: Math.max(0, asNum(raw.MaxNumItems, asNum(setStruct.MaxNumItems, 1))),
    numItemsPower: asNum(raw.NumItemsPower, asNum(setStruct.NumItemsPower, 1.0)),
    withoutReplacement: asBool(raw.bItemsRandomWithoutReplacement, asBool(setStruct.bItemsRandomWithoutReplacement, true)),
    entries,
  };
}

/** Extracts a complete `SupplyCrateSpec` (following `ItemSetsOverride` and per-set `ItemSetOverride`) from cooked `.uasset`s. */
export function extractSupplyCrateSpec(crateUnrealPath: string, contentDir: string): SupplyCrateSpec {
  const cache = new Map();
  const res = resolveCdoChain(crateUnrealPath, contentDir, cache);
  const p = res.properties;

  let rawSets = Array.isArray(p.ItemSets) ? p.ItemSets : [];
  const setsOv = asObjRef(p.ItemSetsOverride);
  if (setsOv?.packagePath && setsOv.packagePath.startsWith("/Game/")) {
    const ov = resolveCdoChain(setsOv.packagePath, contentDir, cache);
    if (Array.isArray(ov.properties.ItemSets)) rawSets = ov.properties.ItemSets;
  }

  const itemSets: CrateItemSet[] = [];
  for (const s of rawSets) {
    if (s && typeof s === "object" && !Array.isArray(s)) {
      const parsed = parseItemSet(s as UPropStruct, contentDir, cache as never);
      if (parsed.entries.length > 0 && parsed.weight > 0) itemSets.push(parsed);
    }
  }

  const stem = res.chain[res.chain.length - 1] ?? path.basename(crateUnrealPath, ".uasset");
  return {
    name: stem.replace(/_C$/i, ""),
    blueprintPath: crateUnrealPath,
    minItemSets: Math.max(1, asNum(p.MinItemSets, 1)),
    maxItemSets: Math.max(1, asNum(p.MaxItemSets, 1)),
    numItemSetsPower: asNum(p.NumItemSetsPower, 1.0),
    setsWithoutReplacement: asBool(p.bSetsRandomWithoutReplacement, true),
    minQualityMult: asNum(p.MinQualityMultiplier, 1.0),
    maxQualityMult: asNum(p.MaxQualityMultiplier, 1.0),
    requiredLevel: asNum(p.RequiredLevelToAccess, 0),
    itemSets,
  };
}

/** Deterministic Mulberry32 PRNG in [0, 1). */
function makeRng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function powerSample(rng: () => number, min: number, max: number, power: number): number {
  if (max <= min) return min;
  const p = power > 0 ? power : 1.0;
  return min + (max - min) * Math.pow(rng(), p);
}

function pickWeightedIndex(rng: () => number, weights: readonly number[], excluded?: Set<number>): number {
  let total = 0;
  for (let i = 0; i < weights.length; i++) {
    if (!excluded?.has(i)) total += weights[i]!;
  }
  if (total <= 0) return -1;
  let r = rng() * total;
  for (let i = 0; i < weights.length; i++) {
    if (excluded?.has(i)) continue;
    r -= weights[i]!;
    if (r <= 0) return i;
  }
  for (let i = weights.length - 1; i >= 0; i--) {
    if (!excluded?.has(i) && weights[i]! > 0) return i;
  }
  return -1;
}

/** Simulates `rolls` openings of `crate` at `lootQualityMult` (matches `GenerateCrateItems` weighted power-curve draws). */
export function simulateSupplyCrate(
  crate: SupplyCrateSpec,
  opts: { rolls?: number; lootQualityMult?: number; seed?: number } = {},
): CrateSimResult {
  const t0 = performance.now();
  const rolls = Math.max(1, Math.floor(opts.rolls ?? 20_000));
  const lootQualityMult = opts.lootQualityMult ?? 1.0;
  const seed = opts.seed ?? 1;
  const rng = makeRng(seed);

  const setWeights = crate.itemSets.map((s) => s.weight);
  const stats = new Map<string, { drops: number; blueprints: number; qtySum: number; qualSum: number; quals: number[] }>();
  let totalItemsDropped = 0;

  for (let r = 0; r < rolls; r++) {
    const numSets = Math.round(powerSample(rng, crate.minItemSets, crate.maxItemSets, crate.numItemSetsPower));
    const crateQualMult =
      (crate.minQualityMult + (crate.maxQualityMult - crate.minQualityMult) * rng()) * lootQualityMult;
    const usedSets = new Set<number>();

    for (let si = 0; si < numSets; si++) {
      const sIdx = pickWeightedIndex(rng, setWeights, crate.setsWithoutReplacement ? usedSets : undefined);
      if (sIdx < 0) break;
      if (crate.setsWithoutReplacement) usedSets.add(sIdx);
      const set = crate.itemSets[sIdx]!;
      const entryWeights = set.entries.map((e) => e.weight);
      const numItems = Math.round(powerSample(rng, set.minNumItems, set.maxNumItems, set.numItemsPower));
      const usedEntries = new Set<number>();

      for (let ei = 0; ei < numItems; ei++) {
        const eIdx = pickWeightedIndex(rng, entryWeights, set.withoutReplacement ? usedEntries : undefined);
        if (eIdx < 0) break;
        if (set.withoutReplacement) usedEntries.add(eIdx);
        const entry = set.entries[eIdx]!;
        if (entry.chanceToGive < 1.0 && rng() > entry.chanceToGive) continue;

        const iIdx = pickWeightedIndex(rng, entry.itemWeights);
        if (iIdx < 0) continue;
        const itemName = entry.items[iIdx]!;
        const qty = Math.max(1, Math.round(powerSample(rng, entry.minQuantity, entry.maxQuantity, entry.quantityPower)));
        const rawQual = powerSample(rng, entry.minQuality, entry.maxQuality, entry.qualityPower);
        const qual = Math.max(0, rawQual * crateQualMult);
        const isBp = entry.forceBlueprint || (entry.blueprintChance > 0 && rng() < entry.blueprintChance);

        let slot = stats.get(itemName);
        if (!slot) {
          slot = { drops: 0, blueprints: 0, qtySum: 0, qualSum: 0, quals: [] };
          stats.set(itemName, slot);
        }
        slot.drops += 1;
        if (isBp) slot.blueprints += 1;
        slot.qtySum += qty;
        slot.qualSum += qual;
        if (slot.quals.length < 512) slot.quals.push(qual);
        totalItemsDropped += 1;
      }
    }
  }

  const items: CrateSimItemStat[] = [...stats.entries()]
    .map(([item, s]) => {
      s.quals.sort((a, b) => a - b);
      const p90 = s.quals.length > 0 ? s.quals[Math.min(s.quals.length - 1, Math.floor(s.quals.length * 0.9))]! : 0;
      return {
        item,
        drops: s.drops,
        dropRatePct: (s.drops / rolls) * 100,
        blueprintRatePct: s.drops > 0 ? (s.blueprints / s.drops) * 100 : 0,
        avgQuantity: s.drops > 0 ? s.qtySum / s.drops : 0,
        avgQuality: s.drops > 0 ? s.qualSum / s.drops : 0,
        p90Quality: p90,
      };
    })
    .sort((a, b) => b.drops - a.drops || a.item.localeCompare(b.item));

  return {
    crate: crate.name,
    rolls,
    lootQualityMult,
    seed,
    elapsedMs: Math.round((performance.now() - t0) * 10) / 10,
    avgItemsPerCrate: totalItemsDropped / rolls,
    uniqueItemsSeen: items.length,
    items,
  };
}

export const CRATE_ALIASES: Record<string, string> = {
  white: "/Game/PrimalEarth/Structures/SupplyCrate_Level03",
  green: "/Game/PrimalEarth/Structures/SupplyCrate_Level15",
  blue: "/Game/PrimalEarth/Structures/SupplyCrate_Level25",
  purple: "/Game/PrimalEarth/Structures/SupplyCrate_Level35",
  yellow: "/Game/PrimalEarth/Structures/SupplyCrate_Level45",
  red: "/Game/PrimalEarth/Structures/SupplyCrate_Level60",
  red_double: "/Game/PrimalEarth/Structures/SupplyCrate_Level60_Double",
  ocean: "/Game/PrimalEarth/Structures/SupplyCrate_OceanInstant",
  swamp_red: "/Game/PrimalEarth/Structures/SupplyCrate_SwampCaveTier3",
  ice_red: "/Game/PrimalEarth/Structures/SupplyCrate_IceCaveTier3",
};

export function resolveCrateAlias(nameOrPath: string): string {
  return CRATE_ALIASES[nameOrPath.trim().toLowerCase()] ?? nameOrPath;
}
