// Structure-site evidence from two decoded recordings (JSONL text).
//
// Structure IDs are session-local (stock and Rust assign different ones), so
// identity is proven by exact site instead: a spawn's class plus the exact
// `loc=[...]` string from its detail. Only sites that are unique on both
// sides pair up. For each paired site, every `LinkedStructuresID[slot]`
// present on either side is resolved through that side's own
// StructureID -> site map and compared in slot order, so a changed ID that
// still points at the same neighboring site reads as sameNeighbor, not as a
// difference. Slots that cannot be resolved on a side are counted as
// unresolved with a reason; they are never guessed.
//
// Protections:
// - Reopen: props attach to the currently open spawn for their GUID. A
//   re-spawn of the same GUID closes the previous occurrence. Occurrences
//   sharing GUID, site and final StructureID merge as one logical structure
//   (channel reopen); a GUID reused at a different site starts fresh, so
//   later props never bleed into the earlier occurrence.
// - ID collision: a positive StructureID claimed by more than one logical
//   structure on a side resolves to nothing (reason `id-collision`).
// - Co-located structures stay ambiguous unless both recordings distinguish
//   every member of the stack by persistent BedID.

export interface StructureSiteRef {
  class: string;
  loc: string;
  bedId?: number;
}

export type StructureUnresolvedReason =
  | "invalid-id"
  | "unknown-id"
  | "id-collision"
  | "ambiguous-site"
  | "missing-location";

export interface StructureSlotSample {
  site: StructureSiteRef;
  slot: number;
  stockId: unknown;
  rustId: unknown;
  stockNeighbor: StructureSiteRef | null;
  rustNeighbor: StructureSiteRef | null;
  stockReason: StructureUnresolvedReason | null;
  rustReason: StructureUnresolvedReason | null;
  // Coverage at the other recording's exact class and coordinates.
  // A spawn there is not proof of the unclaimed ID's identity.
  stockSpawnsAtRustSite?: number;
  rustSpawnsAtStockSite?: number;
}

export interface StructureSideStats {
  spawns: number;
  structureOccurrences: number;
  logicalStructures: number;
  reopenMerged: number;
  structureIdChanges: number;
  orphanProps: number;
  unlocatedStructures: number;
  distinctSites: number;
  uniqueSites: number;
  ambiguousSites: { site: StructureSiteRef; actors: number; structureIDs: number[] }[];
  idCollisions: { structureID: number; sites: StructureSiteRef[] }[];
}

// Partition only unequal positive ID pairs, never all paired actors or all
// slots. Missing, invalid and numerically equal links still get checked in
// slots. A duplicate owner ID prevents proving either its remap or its links.
export interface StructureIdChanges {
  total: number;
  matchedSites: number;
  unresolvedSites: number;
  sameNeighbor: number;
  differentNeighbor: number;
  unresolvedNeighbor: number;
}

export interface StructureSitesDigest {
  pairedSites: number;
  idChanges: StructureIdChanges;
  sites: {
    stockOnly: (StructureSiteRef & { structureID: number })[];
    rustOnly: (StructureSiteRef & { structureID: number })[];
  };
  slots: { total: number; sameNeighbor: number; differentNeighbor: number; unresolved: number; missing: number; extra: number };
  unresolvedReasons: Record<StructureUnresolvedReason, { stock: number; rust: number }>;
  // Full counts across paired slots, independent of sample truncation.
  // Opposite IDs describe the same slots, never an inferred identity.
  unclaimedIds: Record<"stock" | "rust", { id: number; references: number; oppositeIds: number[] }[]>;
  samples: {
    differentNeighbor: StructureSlotSample[];
    unresolved: StructureSlotSample[];
    missing: StructureSlotSample[];
    extra: StructureSlotSample[];
  };
  stock: StructureSideStats;
  rust: StructureSideStats;
}

const SAMPLE_LIMIT = 10;

type RawEvent = {
  dir?: unknown;
  kind?: unknown;
  guid?: unknown;
  actor_guid?: unknown;
  class?: unknown;
  actor?: unknown;
  target?: unknown;
  detail?: unknown;
  props?: unknown;
};

interface Occurrence {
  guid: number;
  cls: string;
  loc: string | null;
  structureIds: number[];
  bedId?: number | null;
  linked: Map<number, unknown>;
}

interface LogicalStructure {
  structureID: number;
  cls: string;
  loc: string | null;
  bedId?: number | null;
  linked: Map<number, unknown>;
}

function isSafeId(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function positiveId(value: unknown): number | null {
  if (typeof value === "number" && Number.isSafeInteger(value) && value > 0) return value;
  if (typeof value === "string" && /^[1-9]\d*$/.test(value)) {
    const n = Number(value);
    return Number.isSafeInteger(n) ? n : null;
  }
  return null;
}

function exactLoc(detail: unknown): string | null {
  if (typeof detail !== "string") return null;
  const loc = detail.match(/^loc=\[([^\]]+)\]/)?.[1];
  if (!loc) return null;
  const parts = loc.split(",");
  if (parts.length !== 3 || parts.some((p) => p.trim() === "" || !Number.isFinite(Number(p)))) return null;
  return loc;
}

function siteRef(cls: string, loc: string, bedId?: number | null): StructureSiteRef {
  return bedId ? { class: cls, loc, bedId } : { class: cls, loc };
}

function siteKey(site: StructureSiteRef): string {
  return site.class + "\0" + site.loc + "\0" + (site.bedId ?? "");
}

function jsonSafe(value: unknown): unknown {
  if (value === null || typeof value === "number" || typeof value === "string" || typeof value === "boolean") return value;
  return String(value);
}

function parseSide(text: string) {
  const occurrences: Occurrence[] = [];
  const openByGuid = new Map<number, Occurrence>();
  let spawns = 0;
  let orphanProps = 0;
  for (const [line, raw] of text.split("\n").entries()) {
    if (!raw.trim()) continue;
    let event: RawEvent;
    try {
      event = JSON.parse(raw) as RawEvent;
    } catch {
      throw Error("Invalid decoded JSON at line " + (line + 1));
    }
    if (!event || typeof event !== "object") throw Error("Invalid decoded event at line " + (line + 1));
    if (event.dir !== "S2C") continue;
    if (event.kind === "spawn") {
      if (!isSafeId(event.guid)) continue;
      spawns++;
      const cls = typeof event.class === "string" && event.class ? event.class
        : typeof event.actor === "string" && event.actor ? event.actor
        : typeof event.target === "string" && event.target ? event.target.split("/")[0]!
        : "UnknownActor";
      const occurrence: Occurrence = { guid: event.guid, cls, loc: exactLoc(event.detail), structureIds: [], linked: new Map() };
      occurrences.push(occurrence);
      // A re-spawned GUID closes the previous occurrence: later props belong
      // to the new one, never to the actor this channel used to carry.
      openByGuid.set(event.guid, occurrence);
      continue;
    }
    if (event.kind !== "props" || !isSafeId(event.guid)) continue;
    const occurrence = openByGuid.get(event.guid);
    if (!occurrence) { orphanProps++; continue; }
    // Props for a subobject carry the parent in actor_guid; they are not the
    // actor's own replicated fields.
    if (event.actor_guid !== undefined && event.actor_guid !== event.guid) continue;
    if (!event.props || typeof event.props !== "object" || Array.isArray(event.props)) continue;
    for (const [name, value] of Object.entries(event.props as Record<string, unknown>)) {
      if (name === "StructureID") {
        const id = positiveId(value);
        if (id !== null) occurrence.structureIds.push(id);
      } else if (name === "BedID") {
        occurrence.bedId = typeof value === "number" && Number.isInteger(value) && value > 0 && value <= 0x7fffffff
          && (occurrence.bedId === undefined || occurrence.bedId === value) ? value : null;
      } else {
        const slot = name.match(/^LinkedStructuresID\[(\d+)\]$/)?.[1];
        if (slot !== undefined) occurrence.linked.set(Number(slot), value);
      }
    }
  }

  // Merge channel reopens: same GUID, same site, same final StructureID is
  // one logical structure whose later props continue the earlier ones.
  const logical: LogicalStructure[] = [];
  let reopenMerged = 0;
  let structureIdChanges = 0;
  const byReopenKey = new Map<string, LogicalStructure>();
  for (const occurrence of occurrences) {
    if (!occurrence.structureIds.length) continue;
    if (new Set(occurrence.structureIds).size > 1) structureIdChanges++;
    const structureID = occurrence.structureIds.at(-1)!;
    const reopenKey = [occurrence.guid, occurrence.cls, occurrence.loc ?? "", structureID].join("\0");
    const existing = byReopenKey.get(reopenKey);
    if (existing) {
      reopenMerged++;
      if (existing.bedId !== occurrence.bedId) existing.bedId = null;
      for (const [slot, value] of occurrence.linked) existing.linked.set(slot, value);
      continue;
    }
    const entry: LogicalStructure = { structureID, cls: occurrence.cls, loc: occurrence.loc, bedId: occurrence.bedId, linked: new Map(occurrence.linked) };
    byReopenKey.set(reopenKey, entry);
    logical.push(entry);
  }

  const spawnCounts = new Map<string, number>(), unreadable = new Map<string, number>();
  for (const o of occurrences) {
    if (o.loc === null) continue;
    const key = siteKey(siteRef(o.cls, o.loc));
    spawnCounts.set(key, (spawnCounts.get(key) ?? 0) + 1);
    if (!o.structureIds.length) unreadable.set(key, (unreadable.get(key) ?? 0) + 1);
  }
  return { logical, unreadable, spawnCounts, spawns, structureOccurrences: occurrences.filter(o => o.structureIds.length).length,
    reopenMerged, structureIdChanges, orphanProps };
}

function indexSide(parsed: ReturnType<typeof parseSide>, unsplittable: Set<string>) {
  const { logical, unreadable, spawnCounts, ...counts } = parsed;
  const byId = new Map<number, LogicalStructure[]>();
  for (const entry of logical) {
    if (entry.loc !== null && unsplittable.has(siteKey(siteRef(entry.cls, entry.loc)))) entry.bedId = null;
    const claimed = byId.get(entry.structureID) ?? [];
    claimed.push(entry);
    byId.set(entry.structureID, claimed);
  }
  const idCollisions = [...byId]
    .filter(([, claimed]) => claimed.length > 1)
    .map(([structureID, claimed]) => ({
      structureID,
      sites: claimed
        .filter((c) => c.loc !== null)
        .map((c) => siteRef(c.cls, c.loc!, c.bedId)),
    }))
    .sort((a, b) => a.structureID - b.structureID);

  const bySite = new Map<string, LogicalStructure[]>();
  for (const entry of logical) {
    if (entry.loc === null) continue;
    const key = siteKey(siteRef(entry.cls, entry.loc, entry.bedId));
    const atSite = bySite.get(key) ?? [];
    atSite.push(entry);
    bySite.set(key, atSite);
  }
  const uniqueBySite = new Map<string, LogicalStructure>();
  const ambiguousSites: StructureSideStats["ambiguousSites"] = [];
  for (const [key, atSite] of bySite) {
    if (atSite.length === 1 && !unreadable.has(key)) {
      uniqueBySite.set(key, atSite[0]!);
    } else {
      const first = atSite[0]!;
      ambiguousSites.push({ site: siteRef(first.cls, first.loc!), actors: atSite.length + (unreadable.get(key) ?? 0),
        structureIDs: atSite.map((a) => a.structureID) });
    }
  }
  ambiguousSites.sort((a, b) => (a.site.class + a.site.loc).localeCompare(b.site.class + b.site.loc));

  const stats: StructureSideStats = {
    ...counts,
    logicalStructures: logical.length,
    unlocatedStructures: logical.filter((e) => e.loc === null).length,
    distinctSites: bySite.size,
    uniqueSites: uniqueBySite.size,
    ambiguousSites,
    idCollisions,
  };
  const spawnsAt = (site: StructureSiteRef) => spawnCounts.get(siteKey(siteRef(site.class, site.loc))) ?? 0;
  return { stats, byId, bySite, uniqueBySite, spawnsAt };
}

type Side = ReturnType<typeof indexSide>;
type Resolution =
  | { ok: true; site: StructureSiteRef }
  | { ok: false; reason: StructureUnresolvedReason; site: StructureSiteRef | null };

function resolveNeighbor(side: Side, id: number | null): Resolution {
  if (id === null) return { ok: false, reason: "invalid-id", site: null };
  const claimed = side.byId.get(id);
  if (!claimed?.length) return { ok: false, reason: "unknown-id", site: null };
  if (claimed.length > 1) return { ok: false, reason: "id-collision", site: null };
  const entry = claimed[0]!;
  if (entry.loc === null) return { ok: false, reason: "missing-location", site: null };
  const site = siteRef(entry.cls, entry.loc, entry.bedId);
  if (!side.uniqueBySite.has(siteKey(site))) return { ok: false, reason: "ambiguous-site", site };
  return { ok: true, site };
}

export function compareStructureSites(stockText: string, rustText: string): StructureSitesDigest {
  const left = parseSide(stockText), right = parseSide(rustText);
  // Never split just the readable subset of a stack on either side.
  const unsplittable = new Set([...left.unreadable.keys(), ...right.unreadable.keys()]);
  for (const side of [left, right]) {
    const seen = new Set<string>();
    for (const { cls, loc, bedId } of side.logical) {
      if (loc === null) continue;
      const key = siteKey(siteRef(cls, loc, bedId));
      if (!bedId || seen.has(key)) unsplittable.add(siteKey(siteRef(cls, loc)));
      seen.add(key);
    }
  }
  const stock = indexSide(left, unsplittable);
  const rust = indexSide(right, unsplittable);

  const onlyOnSide = (side: Side, other: Side) =>
    [...side.bySite.entries()]
      .filter(([key]) => !other.bySite.has(key))
      .flatMap(([, entries]) => entries.map((e) => ({ ...siteRef(e.cls, e.loc!, e.bedId), structureID: e.structureID })))
      .sort((a, b) => (a.class + a.loc).localeCompare(b.class + b.loc));

  const slots = { total: 0, sameNeighbor: 0, differentNeighbor: 0, unresolved: 0, missing: 0, extra: 0 };
  const idChanges: StructureIdChanges = {
    total: 0, matchedSites: 0, unresolvedSites: 0, sameNeighbor: 0, differentNeighbor: 0, unresolvedNeighbor: 0,
  };
  const unresolvedReasons: StructureSitesDigest["unresolvedReasons"] = {
    "invalid-id": { stock: 0, rust: 0 },
    "unknown-id": { stock: 0, rust: 0 },
    "id-collision": { stock: 0, rust: 0 },
    "ambiguous-site": { stock: 0, rust: 0 },
    "missing-location": { stock: 0, rust: 0 },
  };
  const samples: StructureSitesDigest["samples"] = { differentNeighbor: [], unresolved: [], missing: [], extra: [] };
  type Group = { references: number; oppositeIds: Set<number> };
  const unclaimed = { stock: new Map<number, Group>(), rust: new Map<number, Group>() };
  const summarize = (groups: Map<number, Group>) => [...groups].map(([id, group]) => ({
    id, references: group.references, oppositeIds: [...group.oppositeIds].sort((a, b) => a - b),
  })).sort((a, b) => a.id - b.id);
  const sample = (kind: keyof typeof samples, entry: StructureSlotSample) => {
    if (samples[kind].length < SAMPLE_LIMIT) samples[kind].push(entry);
  };

  let pairedSites = 0;
  for (const [key, stockEntry] of stock.uniqueBySite) {
    const rustEntry = rust.uniqueBySite.get(key);
    if (!rustEntry) continue;
    pairedSites++;
    // A unique site alone does not prove a one-to-one ID mapping. Check
    // claims across the entire recording, including unpaired structures.
    const uniqueOwners = stock.byId.get(stockEntry.structureID)!.length === 1
      && rust.byId.get(rustEntry.structureID)!.length === 1;
    if (stockEntry.structureID !== rustEntry.structureID) {
      idChanges.total++;
      if (uniqueOwners) idChanges.matchedSites++;
      else idChanges.unresolvedSites++;
    }
    const site = siteRef(stockEntry.cls, stockEntry.loc!, stockEntry.bedId);
    const indices = [...new Set([...stockEntry.linked.keys(), ...rustEntry.linked.keys()])].sort((a, b) => a - b);
    for (const slot of indices) {
      slots.total++;
      const inStock = stockEntry.linked.has(slot);
      const inRust = rustEntry.linked.has(slot);
      const stockId = positiveId(stockEntry.linked.get(slot));
      const rustId = positiveId(rustEntry.linked.get(slot));
      const base: Omit<StructureSlotSample, "stockReason" | "rustReason" | "stockNeighbor" | "rustNeighbor"> = {
        site,
        slot,
        stockId: inStock ? jsonSafe(stockEntry.linked.get(slot)) : null,
        rustId: inRust ? jsonSafe(rustEntry.linked.get(slot)) : null,
      };
      if (!inRust || !inStock) {
        const present = inStock ? resolveNeighbor(stock, stockId) : resolveNeighbor(rust, rustId);
        const entry: StructureSlotSample = {
          ...base,
          stockNeighbor: inStock ? present.site : null,
          rustNeighbor: inStock ? null : present.site,
          stockReason: inStock && !present.ok ? present.reason : null,
          rustReason: !inStock && !present.ok ? present.reason : null,
        };
        if (inStock) { slots.missing++; sample("missing", entry); }
        else { slots.extra++; sample("extra", entry); }
        continue;
      }
      const stockRes = resolveNeighbor(stock, stockId);
      const rustRes = resolveNeighbor(rust, rustId);
      const entry: StructureSlotSample = {
        ...base,
        stockNeighbor: stockRes.site,
        rustNeighbor: rustRes.site,
        stockReason: stockRes.ok ? null : stockRes.reason,
        rustReason: rustRes.ok ? null : rustRes.reason,
      };
      const outcome = !stockRes.ok || !rustRes.ok ? "unresolved"
        : siteKey(stockRes.site) === siteKey(rustRes.site) ? "sameNeighbor" : "differentNeighbor";
      slots[outcome]++;
      if (stockId !== null && rustId !== null && stockId !== rustId) {
        idChanges.total++;
        idChanges[!uniqueOwners || outcome === "unresolved" ? "unresolvedNeighbor" : outcome]++;
      }
      if (outcome === "unresolved") {
        for (const side of ["stock", "rust"] as const) {
          if (entry[`${side}Reason`] !== "unknown-id") continue;
          const id = positiveId(entry[`${side}Id`])!;
          const group = unclaimed[side].get(id) ?? { references: 0, oppositeIds: new Set<number>() };
          const opposite = positiveId(side === "stock" ? entry.rustId : entry.stockId);
          group.references++;
          if (opposite !== null) group.oppositeIds.add(opposite);
          unclaimed[side].set(id, group);
        }
        if (entry.stockReason === "unknown-id" && rustRes.ok) entry.stockSpawnsAtRustSite = stock.spawnsAt(rustRes.site);
        if (entry.rustReason === "unknown-id" && stockRes.ok) entry.rustSpawnsAtStockSite = rust.spawnsAt(stockRes.site);
        if (!stockRes.ok) unresolvedReasons[stockRes.reason].stock++;
        if (!rustRes.ok) unresolvedReasons[rustRes.reason].rust++;
        sample("unresolved", entry);
      } else if (outcome === "differentNeighbor") sample("differentNeighbor", entry);
    }
  }

  return {
    pairedSites,
    idChanges,
    sites: { stockOnly: onlyOnSide(stock, rust), rustOnly: onlyOnSide(rust, stock) },
    slots,
    unresolvedReasons,
    unclaimedIds: { stock: summarize(unclaimed.stock), rust: summarize(unclaimed.rust) },
    samples,
    stock: stock.stats,
    rust: rust.stats,
  };
}
