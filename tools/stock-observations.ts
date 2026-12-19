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
  ally?:number|null; team?:number|null; damageable?:boolean|null;
  affinity?:number|null; tameable?:boolean|null; health?:number|null; status_health?:number|null;
  stasis: boolean; controller: boolean | null; flight: boolean | null;
  ai?: {key:string; chance:number | null; nodes:FlightNode[] | null}; mode: number | null; pos: number[]; velocity: number[] | null;
};
type Frame = {
  viewer_team?:number|null;
  frame: number; world: number; route_s: number | null; viewer: number[] | null;
  scale: number | null; actors: (State | null)[];
};
const xyz = (p: number[] | null): p is number[] =>
  Array.isArray(p) && p.length === 3 && p.every(Number.isFinite);
const distance = (p: number[] | null, q: number[]) =>
  xyz(p) && xyz(q) ? Math.hypot(...p.map((x,i) => x - q[i])) : Infinity;
const lines = (text: string) => text.trim().split("\n").map(line => JSON.parse(line));

// Report changes only between consecutive observations under the same
// viewer conditions. A write on a team switch or teleport cannot establish
// which side of the boundary caused it. Use the measured pawn position.
function clockEvidence(actors:Actor[],frames:Frame[],spec:Observation,issues:string[],checks:string[]) {
  const team=spec.viewerTeam;
  if (team===undefined) return;
  const route=frames.filter(f=>f.route_s!==null);
  if (!route.some(f=>f.viewer_team===50001 && f.route_s!<5) ||
      !route.some(f=>f.viewer_team===team && f.route_s!>=5) ||
      route.some(f=>f.viewer_team!==(f.route_s!<5?50001:team)))
    issues.push("Incomplete team control");
  // Replay stable positions on the clone's own world clock. The observations,
  // not the range model, decide whether a timer must have been refreshed.
  // Exclude moving wild animals: their position belongs to the simulated run.
  const sampled=new Set<string>();
  for (let j=1;j<frames.length;j++) {
    const f=frames[j], prev=frames[j-1];
    if (f.route_s===null || prev.route_s===null || !xyz(f.viewer) || f.viewer_team!==prev.viewer_team ||
        !Number.isInteger(f.viewer_team) || f.frame!==prev.frame+1 || distance(prev.viewer,f.viewer)>1) continue;
    const view=Math.floor(f.route_s/30), key=view+"/"+f.viewer_team;
    if (!spec.viewers[view] || distance(f.viewer,spec.viewers[view])>1 || sampled.has(key)) continue;
    const targets:string[]=[];
    for (const [i,actor] of actors.entries()) {
      const a=f.actors[i], b=prev.actors[i];
      if (actor.dino && a?.team!==team) continue;
      if (!a || !b || !Number.isFinite(a.ally) || !Number.isFinite(b.ally) ||
          !xyz(a.pos) || distance(a.pos,actor.pos)>1 || distance(b.pos,actor.pos)>1) continue;
      if (a.ally!==b.ally && a.ally!==f.world) {
        issues.push("Unattributed ally change on "+actor.key);
        continue;
      }
      targets.push(["timer",actor.class,...actor.pos,...(actor.dino??[0,0]),a.ally!==b.ally].join(" "));
    }
    if (targets.length) {
      checks.push(["viewer",f.viewer_team,...f.viewer].join(" "),...targets);
      sampled.add(key);
    }
  }
  return actors.map((actor,i)=>{
    const samples=frames.map(f=>f.actors[i]);
    const initial=samples[0];
    const windows=spec.viewers.map((_,view)=>({
      view,control:0,controlWrites:0,observed:0,writes:0,worldMatches:0,outsideSphere:0,
      matchingTeamInside:0,matchingTeamOutside:0,otherTeam:0,centerDisagreements:0,
      first:null as null|{frame:number;world:number;ally:number;delta:number[]},
    }));
    let missing=0;
    for(let j=1;j<frames.length;j++) {
      const f=frames[j], prev=frames[j-1], a=samples[j], before=samples[j-1];
      if (f.route_s===null || prev.route_s===null || f.viewer_team!==prev.viewer_team ||
          f.frame!==prev.frame+1 ||
          Math.floor(f.route_s/30)!==Math.floor(prev.route_s/30)) continue;
      const window=windows[Math.floor(f.route_s/30)];
      if (!window || !a || !before || !xyz(f.viewer) || !xyz(a.pos) || !Number.isFinite(a.ally) ||
          !Number.isFinite(before.ally) || !Number.isFinite(f.world) || !Number.isInteger(a.team) ||
          typeof a.damageable!=="boolean") {missing++; continue;}
      const changed=a.ally!==before.ally;
      // This control uses actor centers. Native overlap uses primitive
      // bounds, so a near-edge disagreement is evidence to inspect.
      const delta=a.pos.map((n,k)=>n-f.viewer![k]);
      const inside=delta.every(n=>Math.abs(n)<=24000);
      if (a.team!==f.viewer_team) window.otherTeam++;
      else if (inside) window.matchingTeamInside++;
      else window.matchingTeamOutside++;
      if (changed!==(a.team===f.viewer_team && a.damageable && inside)) window.centerDisagreements++;
      if (f.viewer_team!==team) {
        window.control++;
        if (changed) window.controlWrites++;
        continue;
      }
      window.observed++;
      if (!changed) continue;
      window.writes++;
      if (a.ally===f.world) window.worldMatches++;
      if (Math.hypot(...delta)>24000) window.outsideSphere++;
      window.first??={frame:f.frame,world:f.world,ally:a.ally!,delta};
    }
    if (missing || !windows[0].control || windows.some(w=>!w.observed)) issues.push("Incomplete clock observations "+actor.key);
    return {key:actor.key,cls:actor.class,dino:actor.dino,team:initial?.team,damageable:initial?.damageable,
      initial:initial?.ally,missing,windows,affinity:initial?.affinity,tameable:initial?.tameable,
      health:initial?.health,statusHealth:initial?.status_health};
  });
}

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
  const clocks=clockEvidence(actors,frames,spec,issues,checks);
  return { name, checks, flightDraws, takeoffs, expected, viewer:head.viewer, frames:frames.length, views, dinos, sites, edges, clocks, issues };
}

export function summarize(dir: string) {
  const read = (file: string) => readFileSync(join(dir,file),"utf8");
  const {name,spec} = JSON.parse(read("input.json"));
  const report = analyze(name,spec,read("parity.jsonl"),read("parity-actors.jsonl"));
  writeFileSync(join(dir,"summary.json"),JSON.stringify(report,null,2));
  console.log(name, report.frames, "frames", report.edges.length, "observed links", report.issues);
  if (report.clocks) {
    const windows=report.clocks.flatMap(c=>c.windows);
    const sum=(key:"observed"|"control"|"controlWrites"|"writes"|"worldMatches"|"outsideSphere"|"centerDisagreements")=>
      windows.reduce((n,w)=>n+w[key],0);
    console.log("Native ally clocks", {comparisons:sum("observed")+sum("control"),controlWrites:sum("controlWrites"),
      writes:sum("writes"),worldMatches:sum("worldMatches"),outsideSphere:sum("outsideSphere"),
      centerDisagreements:sum("centerDisagreements")});
  }
  if (report.issues.length) process.exitCode = 2;
  return report;
}

if (import.meta.main) summarize(process.argv[2]);
