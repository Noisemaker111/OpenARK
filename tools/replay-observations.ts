// Offline actor-observation diagnostics from two decoded recordings.
//
// Input is already-decoded JSONL events (objects) in file order, one array
// per side. Array order is the only timeline: `t_ms` values are session
// clocks and are never compared across sides, and prop values are never
// interpreted as game or AI state. This tool only reports which actors were
// observed, in what order relative to the matched player inputs, and
// whether each side delivered an initial props update and later ones.
//
// Cross-side pairing uses stable identities only, strongest first:
// - dino: class + DinoID1/DinoID2 from props (save-stable across clones);
// - site: class + the exact spawn `loc=[...]` string (unique sites only);
// - ordinal: spawn order within a class, only when both sides spawned the
//   same number of that class, so the pairing is a forced bijection.
// A candidate key must be unique on both sides. Bases are resolved in
// priority order: a stronger basis claims its pairs first, and weaker
// candidates touching a claimed actor are dropped, never overriding the
// stronger identity. Actors left unpaired despite having a candidate are
// reported as ambiguous; actors whose DinoID changed mid-observation are
// unstable and never pair. Session GUIDs and StructureIDs differ between
// sides and are never used as cross-side identity.
//
// "Matched input ordinal" is the count of C2S rpc inputs before the event.
// The matched prefix is the longest common prefix of the two sides' C2S rpc
// name sequences (names align temporally; args carry session GUIDs and
// timestamps, so they are not part of the match). An appearance preceded by
// more inputs than the matched prefix sits beyond the matched region.

export type ActorPairBasis = "dino" | "site" | "ordinal";

export interface ActorSideObservation {
  /** Index in the side's event array of the actor's first observation. */
  firstIndex: number;
  /** Index of the actor's spawn event, or null if it was never spawned. */
  firstSpawnIndex: number | null;
  /** C2S rpc inputs preceding the first observation. */
  inputOrdinal: number;
  /** C2S rpc inputs preceding the spawn, or null without a spawn. */
  spawnInputOrdinal: number | null;
  /** True when an unmatched input preceded the first observation. */
  beyondMatchedPrefix: boolean;
  propsCount: number;
  /** At least one props update was observed. */
  hasInitialProps: boolean;
  /** More than one props update was observed. */
  hasSubsequentProps: boolean;
  rpcCount: number;
  subobjectCount: number;
}

export interface PairedActorObservation {
  identity: string;
  class: string;
  /** All candidate bases that produced this pair, strongest first. */
  basis: ActorPairBasis[];
  stock: ActorSideObservation;
  rust: ActorSideObservation;
  /** rust.inputOrdinal - stock.inputOrdinal. */
  inputOrdinalDelta: number;
}

export interface ReplayObservations {
  inputs: {
    stock: number;
    rust: number;
    /** Length of the longest common C2S rpc name prefix. */
    matchedPrefix: number;
  };
  pairing: {
    paired: number;
    /** Pairs counted once by their strongest basis. */
    byBasis: Record<ActorPairBasis, number>;
    stockOnly: number;
    rustOnly: number;
    ambiguousStock: number;
    ambiguousRust: number;
    samples: {
      stockOnly: string[];
      rustOnly: string[];
      ambiguousStock: string[];
      ambiguousRust: string[];
    };
  };
  appearance: {
    sameInputOrdinal: number;
    stockLater: number;
    rustLater: number;
    beyondMatchedPrefix: number;
  };
  coverage: {
    initial: { both: number; stockOnly: number; rustOnly: number; neither: number };
    subsequent: { both: number; stockOnly: number; rustOnly: number; neither: number };
  };
  sides: {
    stock: { events: number; actors: number; spawns: number };
    rust: { events: number; actors: number; spawns: number };
  };
  actors: PairedActorObservation[];
}

const SAMPLE_LIMIT = 10;
const BASIS_PRIORITY: ActorPairBasis[] = ["dino", "site", "ordinal"];

interface ActorRecord {
  guid: number | null;
  cls: string;
  firstIndex: number;
  firstSpawnIndex: number | null;
  inputOrdinal: number;
  spawnInputOrdinal: number | null;
  propsCount: number;
  rpcCount: number;
  subobjectCount: number;
  dinoIds: Set<string>;
  site: string | null;
  /** Spawn order among same-class spawned actors on this side. */
  spawnOrdinal: number | null;
}

function eventClass(e: any): string {
  if (typeof e?.class === "string" && e.class) return e.class;
  if (typeof e?.actor === "string" && e.actor) return e.actor;
  if (typeof e?.target === "string" && e.target) return e.target.split("/")[0]!;
  // Spawns without a class still carry their object path in the detail.
  const path = typeof e?.detail === "string" ? e.detail.match(/object_path=(\S+)/)?.[1] : undefined;
  if (path) {
    const name = path.slice(path.lastIndexOf(".") + 1).replace(/_\d+$/, "");
    if (name) return name;
  }
  return "UnknownActor";
}

/** The actor an event describes: its parent actor GUID when present. */
function actorGuidOf(e: any): number | null {
  if (Number.isSafeInteger(e?.actor_guid)) return e.actor_guid as number;
  if (Number.isSafeInteger(e?.guid)) return e.guid as number;
  return null;
}

interface SideScan {
  actors: ActorRecord[];
  spawns: number;
  inputNames: string[];
}

function scanSide(events: any[]): SideScan {
  const actors: ActorRecord[] = [];
  const openByGuid = new Map<number, ActorRecord>();
  const spawnOrdinalByClass = new Map<string, number>();
  const inputNames: string[] = [];
  let spawns = 0;

  function recordFor(e: any, index: number): ActorRecord {
    const guid = actorGuidOf(e);
    const open = guid !== null ? openByGuid.get(guid) : undefined;
    if (open) return open;
    const rec: ActorRecord = {
      guid,
      cls: eventClass(e),
      firstIndex: index,
      firstSpawnIndex: null,
      inputOrdinal: inputNames.length,
      spawnInputOrdinal: null,
      propsCount: 0,
      rpcCount: 0,
      subobjectCount: 0,
      dinoIds: new Set(),
      site: null,
      spawnOrdinal: null,
    };
    actors.push(rec);
    if (guid !== null) openByGuid.set(guid, rec);
    return rec;
  }

  for (const [index, e] of events.entries()) {
    if (!e || typeof e !== "object") continue;
    const kind = typeof e.kind === "string" ? e.kind : "";
    if (e.dir === "C2S") {
      if (kind === "rpc") inputNames.push(typeof e.name === "string" ? e.name : "");
      continue;
    }
    if (e.dir !== "S2C") continue;
    if (kind !== "spawn" && kind !== "props" && kind !== "rpc" && kind !== "subobject") continue;

    if (kind === "spawn") {
      spawns++;
      const guid = actorGuidOf(e);
      // A re-spawn of an already-spawned GUID closes the previous
      // occurrence; an implicit pre-spawn record is adopted by its spawn.
      const existing = guid !== null ? openByGuid.get(guid) : undefined;
      if (existing && existing.firstSpawnIndex !== null) openByGuid.delete(guid!);
      const rec = recordFor(e, index);
      rec.cls = eventClass(e);
      rec.firstSpawnIndex = index;
      rec.spawnInputOrdinal = inputNames.length;
      const loc = typeof e.detail === "string" ? e.detail.match(/loc=\[([^\]]*)\]/)?.[1] : undefined;
      rec.site = loc !== undefined ? rec.cls + "|" + loc : null;
      const ordinal = spawnOrdinalByClass.get(rec.cls) ?? 0;
      rec.spawnOrdinal = ordinal;
      spawnOrdinalByClass.set(rec.cls, ordinal + 1);
      continue;
    }

    const rec = recordFor(e, index);
    if (kind === "props") {
      // A component update is not a second actor property sample.
      if (e.actor_guid !== undefined && e.guid !== undefined && e.guid !== e.actor_guid) continue;
      rec.propsCount++;
      const props = e.props;
      if (props && typeof props === "object") {
        const { DinoID1, DinoID2 } = props;
        if (DinoID1 !== undefined && DinoID2 !== undefined && !(DinoID1 === 0 && DinoID2 === 0)) {
          rec.dinoIds.add(rec.cls + "|" + String(DinoID1) + "/" + String(DinoID2));
        }
      }
    } else if (kind === "rpc") {
      rec.rpcCount++;
    } else if (kind === "subobject" && e.name === "deleted" && rec.guid !== null && e.guid === rec.guid) {
      // The actor itself was deleted; later events start a fresh occurrence.
      openByGuid.delete(rec.guid);
    } else {
      rec.subobjectCount++;
    }
  }
  return { actors: mergeReopens(actors), spawns, inputNames };
}

/**
 * Merge channel reopens: a GUID that spawns again for the same class and
 * the same single DinoID is one logical actor observed twice, not two
 * actors sharing an identity. Genuine GUID reuse (different class or
 * DinoID) stays separate. Spawn ordinals are reassigned after merging.
 */
function mergeReopens(actors: ActorRecord[]): ActorRecord[] {
  const byGuid = new Map<number, ActorRecord[]>();
  for (const rec of actors) {
    if (rec.guid === null) continue;
    const list = byGuid.get(rec.guid) ?? [];
    list.push(rec);
    byGuid.set(rec.guid, list);
  }
  const mergedAway = new Set<ActorRecord>();
  for (const list of byGuid.values()) {
    if (list.length < 2) continue;
    const dinoIds = new Set(list.flatMap((r) => [...r.dinoIds]));
    if (dinoIds.size !== 1 || !list.every((r) => r.cls === list[0]!.cls)) continue;
    list.sort((a, b) => a.firstIndex - b.firstIndex);
    const head = list[0]!;
    for (const rec of list.slice(1)) {
      head.propsCount += rec.propsCount;
      head.rpcCount += rec.rpcCount;
      head.subobjectCount += rec.subobjectCount;
      for (const id of rec.dinoIds) head.dinoIds.add(id);
      if (head.firstSpawnIndex === null && rec.firstSpawnIndex !== null) {
        head.firstSpawnIndex = rec.firstSpawnIndex;
        head.spawnInputOrdinal = rec.spawnInputOrdinal;
        head.site = rec.site;
      }
      mergedAway.add(rec);
    }
  }
  const out = actors.filter((r) => !mergedAway.has(r)).sort((a, b) => a.firstIndex - b.firstIndex);
  const ordinalByClass = new Map<string, number>();
  for (const rec of out) {
    if (rec.firstSpawnIndex === null) {
      rec.spawnOrdinal = null;
      continue;
    }
    const ordinal = ordinalByClass.get(rec.cls) ?? 0;
    rec.spawnOrdinal = ordinal;
    ordinalByClass.set(rec.cls, ordinal + 1);
  }
  return out;
}

function uniqueKeyIndex(actors: ActorRecord[], keyOf: (a: ActorRecord) => string | null) {
  const byKey = new Map<string, number[]>();
  actors.forEach((rec, i) => {
    const key = keyOf(rec);
    if (key === null) return;
    const list = byKey.get(key) ?? [];
    list.push(i);
    byKey.set(key, list);
  });
  return byKey;
}

function sideObservation(rec: ActorRecord, matchedPrefix: number): ActorSideObservation {
  return {
    firstIndex: rec.firstIndex,
    firstSpawnIndex: rec.firstSpawnIndex,
    inputOrdinal: rec.inputOrdinal,
    spawnInputOrdinal: rec.spawnInputOrdinal,
    beyondMatchedPrefix: rec.inputOrdinal > matchedPrefix,
    propsCount: rec.propsCount,
    hasInitialProps: rec.propsCount > 0,
    hasSubsequentProps: rec.propsCount > 1,
    rpcCount: rec.rpcCount,
    subobjectCount: rec.subobjectCount,
  };
}

function label(rec: ActorRecord, index: number): string {
  if (rec.dinoIds.size === 1) return "dino:" + [...rec.dinoIds][0]!;
  if (rec.site) return "site:" + rec.site;
  if (rec.spawnOrdinal !== null) return rec.cls + "#" + rec.spawnOrdinal;
  return rec.cls + "@" + index;
}

export function replayObservations(stock: any[], rust: any[], options?: { stableOnly?: boolean; inputLimit?: number }): ReplayObservations {
  const stockScan = scanSide(stock);
  const rustScan = scanSide(rust);

  let matchedPrefix = 0;
  while (
    matchedPrefix < (options?.inputLimit ?? Infinity) &&
    matchedPrefix < stockScan.inputNames.length &&
    matchedPrefix < rustScan.inputNames.length &&
    stockScan.inputNames[matchedPrefix] === rustScan.inputNames[matchedPrefix]
  ) matchedPrefix++;

  // Actors whose DinoID changed mid-observation never pair.
  const unstable = (scan: SideScan) => new Set(scan.actors.flatMap((a, i) => (a.dinoIds.size > 1 ? [i] : [])));
  const stockUnstable = unstable(stockScan);
  const rustUnstable = unstable(rustScan);

  // Candidate edges per basis; a key pairs only when unique on both sides.
  const candidates: Record<ActorPairBasis, { stock: number; rust: number }[]> = { dino: [], site: [], ordinal: [] };
  const candidateBases = new Map<string, Set<ActorPairBasis>>();
  const addCandidate = (basis: ActorPairBasis, s: number, r: number) => {
    if (stockUnstable.has(s) || rustUnstable.has(r)) return;
    candidates[basis].push({ stock: s, rust: r });
    const key = s + ":" + r;
    (candidateBases.get(key) ?? candidateBases.set(key, new Set()).get(key)!).add(basis);
  };

  const stockDino = uniqueKeyIndex(stockScan.actors, (a) => (a.dinoIds.size === 1 ? [...a.dinoIds][0]! : null));
  const rustDino = uniqueKeyIndex(rustScan.actors, (a) => (a.dinoIds.size === 1 ? [...a.dinoIds][0]! : null));
  for (const [key, sList] of stockDino) {
    const rList = rustDino.get(key);
    if (sList.length === 1 && rList?.length === 1) addCandidate("dino", sList[0]!, rList[0]!);
  }

  const stockSite = uniqueKeyIndex(stockScan.actors, (a) => a.site);
  const rustSite = uniqueKeyIndex(rustScan.actors, (a) => a.site);
  for (const [key, sList] of stockSite) {
    const rList = rustSite.get(key);
    if (sList.length === 1 && rList?.length === 1) addCandidate("site", sList[0]!, rList[0]!);
  }

  // Ordinal: forced bijection only when both sides spawned the class equally.
  const spawnedByClass = (actors: ActorRecord[]) => {
    const byClass = new Map<string, number[]>();
    actors.forEach((rec, i) => {
      if (rec.spawnOrdinal === null) return;
      const list = byClass.get(rec.cls) ?? [];
      list.push(i);
      byClass.set(rec.cls, list);
    });
    return byClass;
  };
  const stockByClass = spawnedByClass(stockScan.actors);
  const rustByClass = spawnedByClass(rustScan.actors);
  if (!options?.stableOnly) for (const [cls, sList] of stockByClass) {
    const rList = rustByClass.get(cls);
    if (!rList || rList.length !== sList.length) continue;
    sList.forEach((s, i) => addCandidate("ordinal", s, rList[i]!));
  }

  // Resolve strongest-first: a claimed actor's weaker candidates drop out.
  const pairedStock = new Set<number>();
  const pairedRust = new Set<number>();
  const pairs: { stock: number; rust: number; basis: ActorPairBasis }[] = [];
  for (const basis of BASIS_PRIORITY) {
    for (const edge of candidates[basis]) {
      if (pairedStock.has(edge.stock) || pairedRust.has(edge.rust)) continue;
      // A position or occurrence cannot override an explicit identity, even
      // when the corresponding actor is absent from the other capture.
      if (basis !== "dino" && (stockScan.actors[edge.stock]!.dinoIds.size ||
          rustScan.actors[edge.rust]!.dinoIds.size)) continue;
      pairedStock.add(edge.stock);
      pairedRust.add(edge.rust);
      pairs.push({ ...edge, basis });
    }
  }

  const hadCandidate = (scan: SideScan, side: "stock" | "rust") => {
    const seen = new Set<number>();
    for (const basis of BASIS_PRIORITY) for (const e of candidates[basis]) seen.add(side === "stock" ? e.stock : e.rust);
    return scan.actors.map((_, i) => seen.has(i));
  };
  const stockHad = hadCandidate(stockScan, "stock");
  const rustHad = hadCandidate(rustScan, "rust");
  const ambiguousStockIdx = stockScan.actors.map((_, i) => i).filter((i) => !pairedStock.has(i) && (stockHad[i] || stockUnstable.has(i)));
  const ambiguousRustIdx = rustScan.actors.map((_, i) => i).filter((i) => !pairedRust.has(i) && (rustHad[i] || rustUnstable.has(i)));
  const onlyStockIdx = stockScan.actors.map((_, i) => i).filter((i) => !pairedStock.has(i) && !stockHad[i] && !stockUnstable.has(i));
  const onlyRustIdx = rustScan.actors.map((_, i) => i).filter((i) => !pairedRust.has(i) && !rustHad[i] && !rustUnstable.has(i));

  const byBasis: Record<ActorPairBasis, number> = { dino: 0, site: 0, ordinal: 0 };
  const appearance = { sameInputOrdinal: 0, stockLater: 0, rustLater: 0, beyondMatchedPrefix: 0 };
  const coverage = {
    initial: { both: 0, stockOnly: 0, rustOnly: 0, neither: 0 },
    subsequent: { both: 0, stockOnly: 0, rustOnly: 0, neither: 0 },
  };
  const tally = (bucket: { both: number; stockOnly: number; rustOnly: number; neither: number }, s: boolean, r: boolean) => {
    if (s && r) bucket.both++;
    else if (s) bucket.stockOnly++;
    else if (r) bucket.rustOnly++;
    else bucket.neither++;
  };

  const actors: PairedActorObservation[] = pairs
    .sort((a, b) => a.stock - b.stock)
    .map((pair) => {
      const sRec = stockScan.actors[pair.stock]!;
      const rRec = rustScan.actors[pair.rust]!;
      const basis = BASIS_PRIORITY.filter((b) => candidateBases.get(pair.stock + ":" + pair.rust)?.has(b));
      byBasis[pair.basis]++;
      const sObs = sideObservation(sRec, matchedPrefix);
      const rObs = sideObservation(rRec, matchedPrefix);
      if (sObs.beyondMatchedPrefix || rObs.beyondMatchedPrefix) appearance.beyondMatchedPrefix++;
      else if (sObs.inputOrdinal === rObs.inputOrdinal) appearance.sameInputOrdinal++;
      else if (sObs.inputOrdinal > rObs.inputOrdinal) appearance.stockLater++;
      else appearance.rustLater++;
      tally(coverage.initial, sObs.hasInitialProps, rObs.hasInitialProps);
      tally(coverage.subsequent, sObs.hasSubsequentProps, rObs.hasSubsequentProps);
      const identity =
        pair.basis === "dino"
          ? "dino:" + [...sRec.dinoIds][0]!
          : pair.basis === "site"
            ? "site:" + sRec.site!
            : sRec.cls + "#" + sRec.spawnOrdinal!;
      return {
        identity,
        class: sRec.cls,
        basis,
        stock: sObs,
        rust: rObs,
        inputOrdinalDelta: rObs.inputOrdinal - sObs.inputOrdinal,
      };
    });

  const sample = (idxs: number[], actors: ActorRecord[]) => idxs.slice(0, SAMPLE_LIMIT).map((i) => label(actors[i]!, i));

  return {
    inputs: { stock: stockScan.inputNames.length, rust: rustScan.inputNames.length, matchedPrefix },
    pairing: {
      paired: actors.length,
      byBasis,
      stockOnly: onlyStockIdx.length,
      rustOnly: onlyRustIdx.length,
      ambiguousStock: ambiguousStockIdx.length,
      ambiguousRust: ambiguousRustIdx.length,
      samples: {
        stockOnly: sample(onlyStockIdx, stockScan.actors),
        rustOnly: sample(onlyRustIdx, rustScan.actors),
        ambiguousStock: sample(ambiguousStockIdx, stockScan.actors),
        ambiguousRust: sample(ambiguousRustIdx, rustScan.actors),
      },
    },
    appearance,
    coverage,
    sides: {
      stock: { events: stock.length, actors: stockScan.actors.length, spawns: stockScan.spawns },
      rust: { events: rust.length, actors: rustScan.actors.length, spawns: rustScan.spawns },
    },
    actors,
  };
}
