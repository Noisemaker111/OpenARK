// The native snapshot is a second line of evidence. Never feed these
// load-local IDs into a wire capture from a different server process.
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { Observation } from "./stock-observe.ts";

type Ref = { key: string; id: number; class: string; pos: number[] };
type Actor = Ref & {
  dino?: number[]; links?: number[] | null; refs?: (Ref | null)[] | null;
  spatial: boolean | null; multiplier: number | null; radius_override: number | null;
};
type FlightNode = {
  node:string; tree:string | null; key:string; owner:boolean | null; pawn:boolean | null;
  passed?:boolean; draw?:number;
};
type State = {
  stasis: boolean; controller: boolean | null; flight: boolean | null;
  ai?: {key:string; chance:number | null; nodes:FlightNode[] | null}; mode: number | null; pos: number[]; velocity: number[] | null;
};
type Frame = {
  frame: number; world: number; route_s: number | null; viewer: number[] | null;
  scale: number | null; actors: (State | null)[];
};
const xyz = (p: number[] | null): p is number[] =>
  Array.isArray(p) && p.length === 3 && p.every(Number.isFinite);
const distance = (p: number[] | null, q: number[]) =>
  xyz(p) && xyz(q) ? Math.hypot(...p.map((x,i) => x - q[i])) : Infinity;
const lines = (text: string) => text.trim().split("\n").map(line => JSON.parse(line));

export function analyze(name: string, spec: Observation, parity: string, trace: string) {
  const route = lines(parity);
  const start = route[0], end = route.at(-1);
  if (start.kind !== "start" || start.run !== name || start.mask !== "0" || !start.tick_stasis_ok
    || end.kind !== "end" || end.run !== name || end.reason !== "done"
    || !route.some(r => r.kind === "player" && r.ok && r.freeze_wild === false))
    throw Error("Incomplete stock route or wrong server mask");
  const [head, ...rows] = lines(trace);
  const frames: Frame[] = rows;
  const actors: Actor[] = head.actors;
  if (head.run !== name || head.kind !== "actors" || head.viewer !== "connectionless"
    || !Array.isArray(actors) || !frames.length || frames[0].route_s !== null
    || frames.some((f,i) => !Number.isSafeInteger(f.frame) || (i && frames[i-1].frame >= f.frame)
      || f.actors.length !== actors.length))
    throw Error("Wrong run or malformed observation frames");
  const keys = new Map(actors.map(a => [a.key, a]));
  if (keys.size !== actors.length || actors.some(a => !/^[1-9]\d*$/.test(a.key) || !xyz(a.pos)))
    throw Error("Invalid actor identity");
  const issues: string[] = [];
  const views = spec.viewers.map((pos, i) => {
    const span = frames.filter(f => f.route_s !== null && Math.floor(f.route_s / 30) === i);
    const placed = span.filter(f => distance(f.viewer, pos) <= 1);
    if (!placed.length || (span.at(-1)?.route_s ?? 0) < 30*i+28) issues.push("Incomplete viewer "+i);
    const drift = span.flatMap(f => xyz(f.viewer) ? [distance(f.viewer,pos)] : []);
    if (drift.length !== span.length) issues.push("Missing viewer "+i);
    return { pos, frames: span.length, placed: placed.length,
      maxDisplacement:drift.length ? Math.max(...drift) : null, scales: [...new Set(span.map(f => f.scale))] };
  });
  const checks: string[] = [];
  const flightDraws: string[] = [];
  const takeoffs: {id:number[]; frame:number; world:number; controller:string; task:string}[] = [];
  const dinos = spec.dinos.map(id => {
    const selected = actors.flatMap((a,i) => a.dino?.join(":") === id.join(":") ? [i] : []);
    if (selected.length !== 1) {
      issues.push("Missing or ambiguous dino "+id.join(":"));
      return { id, count: selected.length };
    }
    const i = selected[0];
    // Both BeginFly tasks in the seek tree can retain their last owner.
    // Require the binding itself to change in consecutive frames on the
    // same awake controller. A prior successful roll need not be the cause.
    const seekTask = (n:FlightNode) => n.node==="BeginFly_TK_C" && n.tree==="DinoFlyerSeek_BT";
    for (let j=1;j<frames.length;j++) {
      const prev=frames[j-1], next=frames[j];
      const a=prev.actors[i], b=next.actors[i];
      if (next.frame!==prev.frame+1 || !a?.ai || !b?.ai || a.ai.key!==b.ai.key ||
          !a.controller || !b.controller || a.stasis!==false || b.stasis!==false ||
          a.flight!==false || a.mode!==1 || b.flight!==true || b.mode!==4) continue;
      const bound=b.ai.nodes?.filter(n=>seekTask(n) && n.owner===true && n.pawn===true &&
        a.ai?.nodes?.some(p=>seekTask(p) && p.key===n.key && p.owner===false && p.pawn===false));
      if (bound?.length===1) takeoffs.push({id,frame:next.frame,world:next.world,controller:b.ai.key,task:bound[0].key});
    }
    let last = "", missing = 0, maxDisplacement = 0;
    const changes = frames.flatMap(f => {
      const s = f.actors[i];
      if (!s || !xyz(s.pos) || typeof s.stasis !== "boolean" || typeof s.controller !== "boolean"
          || typeof s.flight !== "boolean" || !Number.isInteger(s.mode)) missing++;
      if (s && xyz(s.pos)) maxDisplacement = Math.max(maxDisplacement, distance(s.pos,actors[i].pos));
      const key = s ? [s.stasis,s.controller,s.flight,s.mode,JSON.stringify(s.ai)].join("/") : "missing";
      if (last === key) return [];
      last = key;
      return [{ frame:f.frame, world:f.world, route_s:f.route_s, viewer:f.viewer, state:s }];
    });
    // Temporaries survive subsequent ticks. Count only changed samples on
    // an executed service belonging to the observed pawn and controller.
    const draws = new Map<string,number>();
    for (const {state:s} of changes) {
      const ai = s?.ai;
      if (!ai || !s) continue;
      for (const n of ai.nodes ?? []) {
        if (n.node!=="DinoShouldFly_SRV_C" || n.tree!=="DinoFlyerSeek_BT"
          || n.owner!==true || n.pawn!==true || !Number.isFinite(n.draw)
          || !Number.isFinite(ai.chance) || typeof n.passed!=="boolean") continue;
        const key=ai.key+"/"+n.key;
        if (draws.get(key)===n.draw) continue;
        draws.set(key,n.draw!);
        if (!s.flight) flightDraws.push([ai.chance,n.draw,n.passed].join(" "));
      }
    }
    // Compare only initial acquisition. Later re-entry depends on the
    // animal's simulated movement. Use actual viewer positions, including
    // gravity, and exclude frames in transit between route waypoints.
    if (frames[0].actors[i]?.stasis && frames[0].actors[i]?.controller === false) {
      for (const [j,pos] of spec.viewers.entries()) {
        const dwell = frames.filter(f => f.route_s !== null && Math.floor(f.route_s/30)===j);
        const first = dwell.find(f => f.actors[i]?.controller);
        const sample = first ?? dwell.at(-1);
        if (sample && xyz(sample.viewer) && sample.scale===1 && sample.actors[i]?.stasis===!first
            && Math.hypot(sample.viewer[0]-pos[0],sample.viewer[1]-pos[1])<1) {
          checks.push(["wake",...id,...sample.viewer,!!first].join(" "));
        } else issues.push("Cannot verify initial controller for "+id.join(":"));
        if (first) break;
      }
    }
    else issues.push("No stasised baseline for "+id.join(":"));
    if (missing) issues.push("Incomplete states for "+id.join(":"));
    return { id, actor:actors[i], missing, maxDisplacement, changes };
  });
  const sites = spec.sites.map((pos,i) => {
    const candidates = actors.filter(a => !a.dino && distance(a.pos,pos) <= 1);
    if (!candidates.length) issues.push("Missing site "+i);
    return candidates;
  });
  const edges = sites.flatMap((owners, source) => owners.flatMap(a => {
    if (!Array.isArray(a.refs) || !Array.isArray(a.links)) {
      issues.push("Missing link arrays on "+a.key);
      return [];
    }
    const {links,refs} = a;
    let slot = 0;
    const result = refs.flatMap((ref,raw) => {
      if (ref === null) return [];
      const index = slot++;
      if (!Number.isInteger(ref.id) || ref.id <= 0 || links[index] !== ref.id) {
        issues.push("Link ID mismatch on "+a.key+" slot "+index);
        return [];
      }
      const target = keys.get(ref.key);
      if (!target) return []; // unsampled endpoint
      const matches = sites.flatMap((group,j) => group.includes(target) ? [j] : []);
      if (matches.length !== 1 || target.id !== ref.id || target.class !== ref.class || distance(target.pos,ref.pos) !== 0) {
        issues.push("Ambiguous or inconsistent target "+ref.key);
        return [];
      }
      checks.push(["link",a.class,...a.pos,index,target.class,...target.pos].join(" "));
      return [{ source, owner:a.key, raw, slot:index, target:matches[0], key:ref.key, id:ref.id }];
    });
    if (slot !== links.length) issues.push("Incomplete linked IDs on "+a.key);
    return result;
  }));
  const expected = (spec.links ?? []).map(([source,slot,target]) => {
    // Never select a duplicate owner by coordinate or a target by numeric
    // ID alone. Each sampled owner must independently agree on the slot.
    const matches = edges.filter(e => e.source===source && e.slot===slot && e.target===target);
    const verified = !!sites[source]?.length && matches.length === sites[source].length;
    if (!verified) issues.push("Unconfirmed link "+source+"["+slot+"] -> "+target);
    return {source,slot,target,verified};
  });
  return { name, checks, flightDraws, takeoffs, expected, viewer:head.viewer, frames:frames.length, views, dinos, sites, edges, issues };
}

export function summarize(dir: string) {
  const read = (file: string) => readFileSync(join(dir,file),"utf8");
  const {name,spec} = JSON.parse(read("input.json"));
  const report = analyze(name,spec,read("parity.jsonl"),read("parity-actors.jsonl"));
  writeFileSync(join(dir,"summary.json"),JSON.stringify(report,null,2));
  console.log(name, report.frames, "frames", report.edges.length, "observed links", report.issues);
  if (report.issues.length) process.exitCode = 2;
  return report;
}

if (import.meta.main) summarize(process.argv[2]);
