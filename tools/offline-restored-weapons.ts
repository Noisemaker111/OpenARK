// Follow a single survivor from the inventory response through item use.
// The isolated server receives request flags, timestamps and item IDs only.
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { actionWindows, compareEffects, decodeReplay, extractEffects, objectId, runOffline } from "./offline-effects.ts";
import { compareInventory, inventoryReference, restoreInputs } from "./offline-inventory.ts";

export function weaponSequence(text:string) {
  const inventory = inventoryReference(text);
  const effects = extractEffects(text,true);
  if (effects.inventory !== inventory.stock.inventory) throw Error("Use request belongs to another inventory");
  const lines = text.split("\n");
  const time = (line:number) => JSON.parse(lines[line-1]).t_ms;
  const start = time(inventory.requests[0].line);
  const finish = Math.max(...inventory.stock.snapshots.map(s=>s.finish!));
  const steps = effects.steps.map(({input,effects}) => {
    const ms = time(input.line)-start+1;
    if (!Number.isSafeInteger(start) || !Number.isSafeInteger(ms) || ms < 1 || input.line <= finish)
      throw Error("Weapon action before inventory completed or missing clock");
    return {input:{...input,ms},effects};
  });
  const actions = steps.map(({input})=>({line:input.line,ms:input.ms,command:input.id || "holster"}));
  const viewing:boolean[] = [];
  const timeline:{change:string;ms:number;line:number}[] = [];
  let current:number|undefined;
  for (const [i,line] of lines.entries()) {
    if (!line.trim()) continue;
    const e = JSON.parse(line);
    if (e.dir==="S2C" && e.kind==="props" && e.guid===effects.pawn && e.props?.CurrentWeapon!==undefined)
      current=objectId(e.props.CurrentWeapon);
    if (i+1 <= finish) continue;
    if (e.dir==="C2S" && e.kind==="rpc" && ["ServerStopFire","ServerStopSecondaryAction"].includes(e.name)) {
      if (!current || e.guid!==current || !Number.isSafeInteger(e.t_ms) || e.args && Object.keys(e.args).length)
        throw Error("Unresolved outgoing weapon release at line "+(i+1));
      actions.push({line:i+1,ms:e.t_ms-start+1,command:"release "+e.name});
    }
    if (e.dir === "C2S" && e.kind === "rpc" && e.name === "ServerSetViewingInventory") {
      if (e.guid !== effects.pawn || typeof e.args?.bIsViewing !== "boolean" || !Number.isSafeInteger(e.t_ms))
        throw Error("Unresolved inventory viewer");
      actions.push({line:i+1,ms:e.t_ms-start+1,command:"view "+e.args.bIsViewing});
    }
    if (e.dir === "S2C" && e.kind === "props" && e.guid === effects.pawn && e.props) {
      if ("CurrentWeapon" in e.props) timeline.push({change:"weapon",ms:e.t_ms-start+1,line:i+1});
      if ("bIsViewingInventory" in e.props) {
        viewing.push(e.props.bIsViewingInventory);
        timeline.push({change:"view "+e.props.bIsViewingInventory,ms:e.t_ms-start+1,line:i+1});
      }
    }
  }
  actions.sort((a,b)=>a.line-b.line);
  const views = actions.filter(a=>a.command.startsWith("view "));
  if (views.length !== viewing.length || views.some((v,i)=>v.command !== "view "+viewing[i]))
    throw Error("Unconfirmed inventory viewing changes");
  const rows = [...inventory.requests.map(r => [r.bag,r.first].join(" ")), "weapons",
    ...actions.map(a=>[a.ms,a.command].join(" "))].join("\n");
  return {inventory,steps,rows,baseline:effects.baseline,actions,viewing,timeline};
}

export function compareRestoredWeapons(ref:ReturnType<typeof weaponSequence>, output:string, cycleSize?:number) {
  const parts = output.split(/^drained\r?$/m);
  if (parts.length !== 2) throw Error("Missing or repeated inventory drain");
  const [before,after] = parts;
  const snapshot = compareInventory(ref.inventory,before+"drained");
  const items = snapshot.rust.snapshots.flatMap(s => s.items);
  const missing = ref.steps.filter(({input})=>{
    if (input.name === "ServerGiveDefaultWeapon") return false;
    const sent = items.filter(i=>i.id === input.id);
    return sent.length !== 1 || sent[0].fields.path !== input.path.toLowerCase();
  }).map(s=>s.input.line);
  // Keep every pre-action property update, including weapon changes during
  // the inventory response. Only collapse the intermediate flush markers.
  const baseline = before.split(/\r?\n/).filter(l=>l.startsWith("pawn ") || l.startsWith("event "));
  const initial:typeof ref.baseline = [];
  const pawn = Number(/^pawn (\d+)\r?$/m.exec(before)?.[1]);
  const viewing:boolean[] = [];
  const timeline:{change:string;ms?:number}[] = [];
  const {lines:replies,timers,cyclesMs}=actionWindows(after,ref.actions,cycleSize);
  for (const line of replies) {
    if (line.startsWith("event ")) {
      const e = JSON.parse(line.slice(6));
      if (e.dir !== "S2C" || e.kind !== "props" || e.guid !== pawn || !e.props) continue;
      if ("CurrentWeapon" in e.props) timeline.push({change:"weapon",ms:e.t_ms});
      if ("bIsViewingInventory" in e.props) {
        viewing.push(e.props.bIsViewingInventory);
        timeline.push({change:"view "+e.props.bIsViewingInventory,ms:e.t_ms});
      }
    }
  }
  const observed = decodeReplay([...baseline,"end 0",...replies].join("\n"),ref.steps,initial);
  const initialMatch = isDeepStrictEqual(initial,ref.baseline);
  const viewingMatch = isDeepStrictEqual(viewing,ref.viewing);
  const orderMatch = isDeepStrictEqual(timeline.map(t=>t.change),ref.timeline.map(t=>t.change));
  const differences = compareEffects(ref.steps,observed);
  const status = !initialMatch || !viewingMatch || !orderMatch || differences.length || missing.length ? "different"
    : snapshot.problems.length || snapshot.unreadable.rust ? "incomplete" : "observed-match";
  return {status,cyclesMs,initialMatch,initial,expectedInitial:ref.baseline,viewingMatch,viewing,expectedViewing:ref.viewing,
    orderMatch,timeline,expectedTimeline:ref.timeline,timers,observed,differences,missing,
    delivered:snapshot.delivered,problems:snapshot.problems};
}

// This comparison is deliberately Rust-to-Rust. The recorded session has
// no restart. Item use here only selects equipment, without spending it.
export function compareRejoin(ref:ReturnType<typeof weaponSequence>, before:string, after:string) {
  const actions = compareRestoredWeapons(ref,before);
  const previous = compareInventory(ref.inventory,before.split(/^drained\r?$/m)[0]+"drained");
  const {rust:_, ...inventory} = compareInventory({...ref.inventory,stock:previous.rust},after);
  const expected = [...actions.initial,...actions.observed.flat()].at(-1);
  const actual:typeof ref.baseline = [];
  const events = after.split(/\r?\n/).filter(line=>line.startsWith("pawn ") || line.startsWith("event "));
  decodeReplay([...events,"end 0"].join("\n"),[],actual);
  const weaponMatch = !!expected?.weapon && isDeepStrictEqual(actual,[expected]);
  const status = !weaponMatch || inventory.status === "different" ? "different"
    : !previous.delivered || previous.problems.length || previous.unreadable.rust || inventory.status === "incomplete"
    ? "incomplete" : "preserved";
  return {status,inventory,expected,actual,weaponMatch};
}

export type Checkpoint = "final" | "changed" | "holstered";

// A round trip ending with the initial weapon cannot expose a stale save.
// Select a recorded prefix by item identity, never a fixture-specific index.
export function checkpointSequence(ref:ReturnType<typeof weaponSequence>, stop:Checkpoint) {
  if (stop === "final") return ref;
  const initial = ref.baseline.at(-1)?.item;
  const changed = ref.steps.find(({input,effects}) => {
    const last = effects.at(-1);
    if (stop === "holstered") return !input.id && last?.weapon === "WeapFists_C";
    return input.id && input.id !== initial && last?.item === input.id;
  });
  if (!changed) throw Error("Missing recorded weapon checkpoint: "+stop);
  const actions = ref.actions.filter(a=>a.line<=changed.input.line);
  const steps = ref.steps.filter(s=>s.input.line<=changed.input.line);
  const viewing = ref.viewing.slice(0,actions.filter(a=>a.command.startsWith("view ")).length);
  const rows = [ref.rows.split("\nweapons\n")[0],"weapons",...actions.map(a=>a.ms+" "+a.command)].join("\n");
  const next = ref.steps[steps.length]?.input.line ?? Infinity;
  let views=0;
  const timeline=ref.timeline.filter(t=>t.line<next && (t.change==="weapon" || ++views<=viewing.length));
  return {...ref,steps,actions,viewing,rows,timeline};
}

export async function restoredWeapons(args:string[], publish:(path:string)=>void, binary?:string, rejoin?:Checkpoint) {
  const start = performance.now();
  const {text,fixture} = restoreInputs(args,"inventory");
  const full = weaponSequence(text);
  const ref = rejoin ? checkpointSequence(full,rejoin) : full;
  const {dir,output,evidence,restart} = await runOffline(text,ref.rows,start,{...fixture,mods:ref.inventory.mods,
    rejoinRequests:rejoin ? ref.rows.split("\nweapons\n")[0] : undefined},binary);
  const result = compareRestoredWeapons(ref,output);
  const path = join(dir,"report.json");
  const scope = "Restored inventory, ordered viewing flags and weapon references, trigger releases during unequip, item identity and ammo. Null means omitted. Timers advance in isolation. Transport latency, world ticks, firing and reloads excluded.";
  const continuity = restart && {checkpoint:rejoin,scope:"Rust disconnect, shutdown save, new process and inventory requests only.",
    save:restart.save,profile:restart.profile,ms:restart.ms,...compareRejoin(ref,output,restart.output)};
  writeFileSync(path,JSON.stringify({scope,...evidence,survivor:ref.inventory.survivor,actions:ref.actions,steps:ref.steps,...result,continuity},null,2)+"\n");
  publish(path);
  console.log(result.status,result.delivered,"items delivered before",ref.steps.length,"weapon actions,",
    result.missing.length,"missing or ambiguous items,",result.differences.length,"different transitions.",dir);
  if (continuity) console.log("Rust cold rejoin",continuity.status,continuity.inventory.delivered,
    "items, weapon match",continuity.weaponMatch,continuity.inventory.byField);
  return result.status === "different" || continuity?.status === "different" ? 1
    : result.status === "incomplete" || continuity?.status === "incomplete" ? 2 : 0;
}
