// Follow a single survivor from the inventory response through item use.
// The isolated server receives request flags, timestamps and item IDs only.
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { compareEffects, decodeReplay, extractEffects, runOffline } from "./offline-effects.ts";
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
  for (const [i,line] of lines.entries()) {
    if (!line.trim() || i+1 <= finish) continue;
    const e = JSON.parse(line);
    if (e.dir === "C2S" && e.kind === "rpc" && e.name === "ServerSetViewingInventory") {
      if (e.guid !== effects.pawn || typeof e.args?.bIsViewing !== "boolean" || !Number.isSafeInteger(e.t_ms))
        throw Error("Unresolved inventory viewer");
      actions.push({line:i+1,ms:e.t_ms-start+1,command:"view "+e.args.bIsViewing});
    }
    if (e.dir === "S2C" && e.kind === "props" && e.guid === effects.pawn && "bIsViewingInventory" in (e.props ?? {}))
      viewing.push(e.props.bIsViewingInventory);
  }
  actions.sort((a,b)=>a.line-b.line);
  const views = actions.filter(a=>a.command.startsWith("view "));
  if (views.length !== viewing.length || views.some((v,i)=>v.command !== "view "+viewing[i]))
    throw Error("Unconfirmed inventory viewing changes");
  const rows = [...inventory.requests.map(r => [r.bag,r.first].join(" ")), "weapons",
    ...actions.map(a=>[a.ms,a.command].join(" "))].join("\n");
  return {inventory,steps,rows,baseline:effects.baseline,actions,viewing};
}

export function compareRestoredWeapons(ref:ReturnType<typeof weaponSequence>, output:string) {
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
  let next = 0;
  const replies = after.trim().split(/\r?\n/).filter(line=>{
    if (line.startsWith("end ")) {
      const action = ref.actions[next++];
      if (!action || line !== "end "+action.ms) throw Error("Unexpected action receipt");
      // A viewing request can arrive with the holster request. Preserve
      // all weapon changes in the enclosing weapon action window.
      return !action.command.startsWith("view ");
    }
    if (line.startsWith("event ")) {
      const e = JSON.parse(line.slice(6));
      if (e.dir === "S2C" && e.kind === "props" && e.guid === pawn && "bIsViewingInventory" in (e.props ?? {}))
        viewing.push(e.props.bIsViewingInventory);
    }
    return true;
  });
  if (next !== ref.actions.length) throw Error("Missing action receipt");
  const observed = decodeReplay([...baseline,"end 0",...replies].join("\n"),ref.steps,initial);
  const initialMatch = isDeepStrictEqual(initial,ref.baseline);
  const viewingMatch = isDeepStrictEqual(viewing,ref.viewing);
  const differences = compareEffects(ref.steps,observed);
  const status = !initialMatch || !viewingMatch || differences.length || missing.length ? "different"
    : snapshot.problems.length || snapshot.unreadable.rust ? "incomplete" : "observed-match";
  return {status,initialMatch,initial,expectedInitial:ref.baseline,viewingMatch,viewing,expectedViewing:ref.viewing,
    observed,differences,missing,
    delivered:snapshot.delivered,problems:snapshot.problems};
}

export function restoredWeapons(args:string[], publish:(path:string)=>void, binary?:string) {
  const start = performance.now();
  const {text,fixture} = restoreInputs(args,"inventory");
  const ref = weaponSequence(text);
  const {dir,output,evidence} = runOffline(text,ref.rows,start,{...fixture,mods:ref.inventory.mods},binary);
  const result = compareRestoredWeapons(ref,output);
  const path = join(dir,"report.json");
  const scope = "Restored survivor inventory, viewing flags and weapon transitions in one session. Other actions, ammunition and world ticks excluded.";
  writeFileSync(path,JSON.stringify({scope,...evidence,survivor:ref.inventory.survivor,actions:ref.actions,steps:ref.steps,...result},null,2)+"\n");
  publish(path);
  console.log(result.status,result.delivered,"items delivered before",ref.steps.length,"weapon actions,",
    result.missing.length,"missing or ambiguous items,",result.differences.length,"different transitions.",dir);
  return result.status === "different" ? 1 : result.status === "incomplete" ? 2 : 0;
}
