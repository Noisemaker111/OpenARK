// Rank experiments on already paired actors. Field names suggest where to
// investigate, never whether a value is correct. Leave compareWorld untouched.
import type {compareWorld} from "./offline-world.ts";

const work = {
  baseline: ["First actor update",
    "Compare native and cooked class defaults with the first update for an owner and a spectator. Change a true default to false, then restore it. Check actual client values after each update and reconnect."],
  structures: ["Structure ownership and access",
    "Trace owner, tribe and stranger through a door, container and bed. Check both successful and rejected requests, lock and fuel state, and persistence after restart. Never expose a PIN."],
  links: ["Structure identity",
    "Resolve each ordered neighbor within its own server run. Check missing targets at a second viewpoint and after reload. Never copy numeric IDs across runs."],
  clocks: ["Timers and elapsed time",
    "Match world time and save age. Sample before and after entering ally range and at both sides of an upload deadline. Compare the action allowed at each boundary."],
  motion: ["Movement and possession",
    "Record possession, wake, controller changes, movement and flight on one timeline. Compare the same creature or pawn at the same simulation step, including a stationary control."],
  stats: ["Survivor and creature stats",
    "Use identical player rates and class packages. Compare base, current and maximum values before the first tick, after a timed tick and after reload. Include an overloaded survivor."],
  other: ["Other fields",
    "Inspect the first differing field by class. Verify decoding, ownership and saved overrides before changing a handler."],
} as const;
type Group = keyof typeof work;
function group(field:string):Group {
  const key=field.replace(/\[\d+\]$/,"");
  if (/^(Role|RemoteRole|bCanBeDamaged|bReplicateMovement)$/.test(key)) return "baseline";
  if (/^(StructureID|LinkedStructuresID)$/.test(key)) return "links";
  if (/^(UploadEarliestValidTime|LastInAllyRangeTime)$/.test(key)) return "clocks";
  if (/^(Controller|ReplicatedMovement|ReplicatedMovementMode|bIsFlying|LastMovementDesiredRotation|RemoteViewPitch|\$spawn)$/.test(key)) return "motion";
  if (/^(OwningPlayerName|bIsLocked|bIsPinLocked|bAdminOnlyAccess|DoorOpenState|bIsFoundation|PlacedOnFloorStructure|bHasFuel|LastActivatedTime|LastDeactivatedTime|SeatedCharacter|LinkedPlayerID|LinkedPlayerName|BedName|NextAllowedUseTime)$/.test(key)) return "structures";
  if (/^(PlayerCharacterStatus\.|DinoCharacterStatus|Replicated(CurrentHealth|MaxHealth|MaxTorpor|Weight)$|RequiredTameAffinity$)/.test(key)) return "stats";
  return "other";
}

export function worldWork(pairs:Pick<ReturnType<typeof compareWorld>["pairs"][number],"key"|"changes">[]) {
  const counts=()=>({total:0,changed:0,stockOnly:0,rustOnly:0,unresolved:0});
  function batch(id:Group) {
    const [label,probe]=work[id];
    return {id,label,probe,...counts(),actors:0,firstChange:"",fields:new Set<string>()};
  }
  const groups=new Map<Group,ReturnType<typeof batch>>();
  // Cross-check the initial serializer in both directions. A zero can be
  // a real change from a nonzero class default. Keep these in their groups.
  const stockZeros=new Map<string,number>();
  for (const pair of pairs) {
    const seen=new Set<Group>();
    for (const {field,kind,stock} of pair.changes) {
      if (kind!=="changed" && kind!=="stockOnly" && kind!=="rustOnly" && kind!=="unresolved")
        throw Error("Unhandled field difference "+kind);
      const id=group(field);
      if (kind==="stockOnly" && (stock===false || stock===0 || stock===""))
        stockZeros.set(field,(stockZeros.get(field)??0)+1);
      const row=groups.get(id)??batch(id);
      groups.set(id,row);
      if (!seen.has(id)) row.actors++;
      seen.add(id);
      row.total++;
      row[kind]++;
      row.fields.add(field);
      if (kind==="changed" && !row.firstChange) row.firstChange=pair.key+" / "+field;
    }
  }
  const batches=[...groups.values()].map(({fields,...row})=>({...row,fields:[...fields].sort()}))
    .sort((a,b)=>b.total-a.total || a.id.localeCompare(b.id));
  return {paired:pairs.length,total:batches.reduce((n,b)=>n+b.total,0),batches,
    stockZeros:[...stockZeros].sort(([a],[b])=>a.localeCompare(b))};
}

export function workLines(plan:ReturnType<typeof worldWork>) {
  return [
    "WORLD EXPERIMENTS   /   "+plan.total+" raw field differences on "+plan.paired+" paired actors",
    "Ranked by count. One actor can occur in several groups. Counts are neither bugs nor a completion score.",
    "Included above   stock alone sent false, zero or empty text "+plan.stockZeros.reduce((n,[,v])=>n+v,0)+" times.",
    ...plan.batches.flatMap(b=>[
      b.label+"   "+b.total+" fields on "+b.actors+" actors   both sent different values "+b.changed+
        "   stock only "+b.stockOnly+"   Rust only "+b.rustOnly+"   unresolved "+b.unresolved,
      ...(b.firstChange?["  First differing value   "+b.firstChange]:[]),
      "  "+b.probe,
    ]),
  ];
}
