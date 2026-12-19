// Replay only the survivor's initial inventory requests. The adapter gets
// the original world, profile, mounted content and flags, never response data.
import { readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { itemId, objectId, runOffline } from "./offline-effects.ts";
import { detectContentDir } from "./rust-loop.ts";
import { creationEvidence, itemTiming } from "./offline-item-timing.ts";

const root = resolve(import.meta.dir,"..");
const start = "ClientStartReceivingActorItems", finish = "ClientFinishedReceivingActorItems";
const add = "ClientAddActorItem";
type Event = { dir: string; kind: string; name?: string; detail?: string; guid?: number; hex?: string; bytes?: number;
  args?: Record<string, unknown>; props?: Record<string, unknown>; error?: string };
type Item = { partial?: boolean; id: string; line: number; fields: Record<string,string> };
type Snapshot = { equipped: boolean; start: number; finish?: number; items: Item[]; unknown: number[] };

function flag(v: unknown) {
  if (typeof v !== "boolean") throw Error("Missing inventory flag");
  return v;
}

function readItem(row: Event, line: number): Item {
  const info = row.args?.ItemInfo;
  if (typeof info !== "string") throw Error("Missing item info at " + line);
  const path = /(?:^|;)item_path=([^;]+)/.exec(row.detail ?? "")?.[1];
  if (!path) throw Error("Unresolved item path at " + line);
  // The decoder prints Rust debug fields, including quoted strings and
  // arrays containing commas. The archetype GUID is local to each session.
  const fields: Record<string,string> = {};
  const body = /^ItemNetInfo\(ItemNetInfo \{ (.*) \}\)$/.exec(info)?.[1];
  if (!body) throw Error("Malformed item at " + line);
  const stack: string[] = [];
  let start = 0, quoted = false;
  for (let i=0; i<=body.length; i++) {
    const ch = body[i];
    if (quoted && ch === "\\") { i++; continue; }
    if (ch === '"') { quoted = !quoted; continue; }
    if (quoted) continue;
    const open = "([{".indexOf(ch);
    if (open >= 0) stack.push(")]}"[open]);
    if (")]}".includes(ch) && stack.pop() !== ch) throw Error("Bad item nesting at " + line);
    if (stack.length || (ch !== "," && i !== body.length)) continue;
    const match = /^(\w+): (.+)$/.exec(body.slice(start,i).trim());
    if (!match || match[1] in fields) throw Error("Malformed item at " + line);
    fields[match[1]] = match[2];
    start = i+1;
  }
  if (start !== body.length+1) throw Error("Unterminated item at " + line);
  // Older complete decodes only supported an absent custom block.
  if (fields.custom_item_data === "CustomItemFields { records: [], colors: [], resources: [] }") {
    delete fields.custom_item_data;
  } else if (fields.custom_item_data) {
    const refs = new Map<string,string>();
    for (const [,id,p] of (row.detail ?? "").matchAll(/(?:^|;)item_ref:(\d+)=(\/[^;]+)/g)) {
      if (refs.has(id) && refs.get(id) !== p.toLowerCase()) throw Error("Ambiguous item reference at " + line);
      refs.set(id,p.toLowerCase());
    }
    // A literal string in a mod's settings can itself contain "NetworkGuid(42)".
    fields.custom_item_data = fields.custom_item_data.replace(/"(?:[^"\\]|\\.)*"|NetworkGuid\((\d+)\)/g,
      (token,id) => {
        if (!id || id === "0") return token;
        const target = refs.get(id);
        if (!target) throw Error("Unresolved custom item reference at " + line);
        return "Path("+JSON.stringify(target)+")";
      });
  }
  if (!fields.item_quantity || !fields.slot_index || !fields.item_stat_values || !fields.is_engram)
    throw Error("Incomplete item at " + line);
  const id = itemId([Number(fields.item_id1), Number(fields.item_id2)]);
  delete fields.item_archetype;
  fields.path = path.toLowerCase();
  fields.equip = String(flag(row.args?.bEquipItem));
  fields.hud = String(flag(row.args?.ShowHUDNotification));
  return {id, line, fields};
}

function collect(rows: Event[], controller: number, inventory: number, from: number, original: boolean) {
  const snapshots: Snapshot[] = [], outside: Item[] = [], problems: string[] = [];
  const snippets: {line:number; bytes:number; hex:string}[] = [];
  const bindings: string[] = [];
  let active: Snapshot | undefined;
  for (let i = from; i < rows.length; i++) {
    const e = rows[i], line = i+1;
    if (e.dir !== "S2C") continue;
    if (e.name === "NetAddItemToSlot" && e.guid === inventory)
      bindings.push(JSON.stringify(e.args));
    if (e.guid !== controller) {
      if (!original && (e.name === add || e.name === start || e.name === finish))
        problems.push("wrong controller at " + line);
      continue;
    }
    if (e.kind === "raw_undecoded" && active) {
      active.unknown.push(line);
      if (e.error?.includes("ItemNetInfo frame mismatch") && e.bytes && e.hex && /^(?:[0-9a-f]{2})+$/i.test(e.hex))
        snippets.push({line,bytes:e.bytes,hex:e.hex});
    }
    if (e.name !== start && e.name !== finish && e.name !== add) continue;
    if (objectId(e.args?.forInventory) !== inventory) {
      if (!original) problems.push("wrong inventory at " + line);
      continue;
    }
    if (e.name === add) {
      (active?.items ?? outside).push(readItem(e, line));
      continue;
    }
    const equipped = flag(e.args?.bEquippedItems);
    if (e.name === start) {
      if (active) problems.push("nested start at " + line);
      snapshots.push(active = {equipped, start:line, items:[], unknown:[]});
    } else {
      if (!active || active.equipped !== equipped) problems.push("unpaired finish at " + line);
      if (active) active.finish = line;
      active = undefined;
      // Later stock item mutations have unrelated inputs. Rust receives
      // no other inputs, so inspect everything through queue exhaustion.
      if (original && snapshots.length === 2) break;
    }
  }
  if (active) problems.push("missing finish");
  return {original, inventory, snapshots, outside, problems, bindings, snippets};
}

function ownedReference(hex: string, pawn: number) {
  const b = Buffer.from(hex, "hex");
  return b.length >= 10 && b.length*2 === hex.length && b.readUInt32LE() === pawn &&
    b.readUInt32LE(4) === b.length-8 && b.at(-1) === 0 && b.toString("utf8",8,b.length-1) === "PrimalInventory1";
}

export function inventoryReference(text: string) {
  const rows: Event[] = text.trim().split("\n").map(line => JSON.parse(line));
  const at = rows.findIndex(e => e.dir === "C2S" && e.name === "ServerAcknowledgePossession");
  const controller = rows[at]?.guid;
  if (!controller) throw Error("Missing player possession");
  const pawn = objectId(rows[at].args?.P);
  const inventories = new Set<number>(), mods = new Set<string>();
  const props: Record<string,unknown> = {};
  for (const e of rows) {
    if (e.dir === "S2C" && e.guid === pawn) Object.assign(props,e.props);
    if (e.name === "NMT_ArkModInfo") {
      const id = /^id=(\d+)\b/.exec(e.detail ?? "")?.[1];
      if (!id) throw Error("Unresolved mod ID");
      mods.add(id);
    }
    for (const m of (e.detail ?? "").matchAll(/(?:^|;)ref:(\d+)=([a-f0-9]+)/gi))
      if (ownedReference(m[2],pawn)) inventories.add(Number(m[1]));
  }
  const [inventory] = inventories;
  if (pawn <= 1 || inventories.size !== 1 || inventory <= 1 || objectId(props.Controller) !== controller ||
      !Number.isSafeInteger(props.LinkedPlayerDataID) || Number(props.LinkedPlayerDataID) <= 0)
    throw Error("Cannot tie the survivor to one inventory and controller");
  const requests: {line:number; bag:boolean; first:boolean}[] = [];
  for (let i = at+1; i < rows.length && requests.length < 2; i++) {
    const e = rows[i];
    if (e.dir !== "C2S" || e.guid !== controller || e.name !== "ServerRequestActorItems") continue;
    const guid = objectId(e.args?.forInventory);
    if (guid !== inventory && !(guid === 1 && ownedReference(/^inline:([a-f0-9]+)/i.exec(e.detail ?? "")?.[1] ?? "",pawn))) continue;
    requests.push({line:i+1, bag:flag(e.args?.bInventoryItems), first:flag(e.args?.bIsFirstSpawn)});
  }
  if (requests.length !== 2 || requests[0].bag === requests[1].bag || !requests.every(r => r.first))
    throw Error("Need initial equipped and bag requests for the same survivor");
  const stock = collect(rows,controller,inventory,requests[0].line,true);
  if (stock.problems.length || stock.outside.length || stock.snapshots.length !== 2 ||
      stock.snapshots.some((s,i) => s.start <= requests[i].line || s.equipped === requests[i].bag) ||
      !stock.snapshots.some(s => s.items.length))
    throw Error("Missing or ambiguous original inventory boundaries");
  return {survivor:String(props.LinkedPlayerDataID), requests, mods:[...mods], stock};
}

// Run the original snippets through the same UE reader in a separate process,
// after Rust has exited and the isolated inputs have been removed.
function inspectItems(binary: string, ref: ReturnType<typeof inventoryReference>) {
  const {snippets} = ref.stock;
  if (!snippets.length) return;
  const data = snippets.map(s => s.bytes+" "+s.hex).join("\n")+"\n";
  const inspected = Bun.spawnSync([binary,"--inspect-items"], {
    stdin:Buffer.from(data), stdout:"pipe", stderr:"pipe", timeout:10000,
  });
  if (inspected.exitCode !== 0) throw Error("Stock item inspection failed");
  attachPrefixes(ref, inspected.stdout.toString().trim().split(/\r?\n/));
}

export function attachPrefixes(ref: ReturnType<typeof inventoryReference>, lines: string[]) {
  const {snippets,snapshots,inventory} = ref.stock;
  if (snippets.length !== lines.length) throw Error("Incomplete item inspection");
  for (const [i,{line}] of snippets.entries()) {
    const tokens = lines[i].split(" ");
    if (tokens.length !== 7 || Number(tokens[0]) !== inventory) continue;
    const [,lo,hi,item_quantity,custom_item_id,slot_index,creation_time] = tokens;
    const snapshot = snapshots.find(s => s.unknown.includes(line));
    if (!snapshot) throw Error("Unpaired partial item");
    snapshot.unknown = snapshot.unknown.filter(n => n !== line);
    snapshot.items.push({id:itemId([Number(lo),Number(hi)]),line,partial:true,
      fields:{item_quantity,custom_item_id,slot_index,creation_time}});
  }
}

export function compareInventory(ref: ReturnType<typeof inventoryReference>, output: string) {
  const survivor = /^survivor (\d+)\r?$/m.exec(output)?.[1];
  const header = /^inventory (\d+) (\d+) (\d+) (\d+) (\d+)\r?$/m.exec(output);
  if (survivor !== ref.survivor || !header || !output.trimEnd().endsWith("\ndrained"))
    throw Error("Survivor mismatch or replay did not drain");
  const [controller,inventory,equipped,bag,recipes] = header.slice(1).map(Number);
  const events = output.slice(header.index).split("\n").filter(l => l.startsWith("event ")).map(l => JSON.parse(l.slice(6)));
  const rust = collect(events,controller,inventory,0,false);
  const {stock} = ref;
  const problems = [...rust.problems];
  if (rust.outside.length) problems.push(rust.outside.length + " items outside response");
  if (JSON.stringify(stock.bindings) !== JSON.stringify(rust.bindings)) problems.push("additional or changed slot messages");
  if (rust.snapshots.length !== stock.snapshots.length) problems.push("response count");
  const changes = [], missing: Item[] = [], extra: Item[] = [], unverified: Item[] = [];
  const byField: Record<string,number> = {};
  const rawByField: Record<string,number> = {};
  const timing = itemTiming(output);
  const creationTimes = [];
  const checkUnique = (snapshots: Snapshot[], original: boolean) => {
    const seen = new Set<string>();
    for (const s of snapshots) for (const item of s.items) {
      if (seen.has(item.id)) {
        if (original) throw Error("Duplicate item in original snapshot");
        problems.push("duplicate item " + item.id);
      }
      seen.add(item.id);
    }
  };
  checkUnique(stock.snapshots,true);
  checkUnique(rust.snapshots,false);
  // Recovered headers were appended after the full decodes. Compare them
  // at their actual wire positions. One missing item must not shift every
  // following item into a fictitious order mismatch.
  const order = stock.snapshots.map((s,i) => {
    const sent = rust.snapshots[i]?.items ?? [];
    const ids = (items: Item[]) => [...items].sort((a,b) => a.line-b.line).map(it => it.id);
    const a = ids(s.items), b = ids(sent);
    const stockSet = new Set(a), rustSet = new Set(b);
    const expected = a.filter(id => rustSet.has(id)), actual = b.filter(id => stockSet.has(id));
    const first = expected.findIndex((id,n) => id !== actual[n]);
    if (first >= 0) problems.push("shared item order differs in response " + (i+1));
    return {equipped:s.equipped, compared:expected.length,
      firstDifference:first < 0 ? null : {index:first, expected:expected[first], actual:actual[first]}};
  });
  let common = 0, partialMatches = 0;
  for (const [i,s] of stock.snapshots.entries()) {
    const actual = rust.snapshots[i];
    if (s.equipped !== actual?.equipped) problems.push("wrong response " + (i+1));
    const items = new Map(s.items.map(item => [item.id,item]));
    for (const item of actual?.items ?? []) {
      const expected = items.get(item.id);
      if (!expected) {
        (s.unknown.length ? unverified : extra).push(item);
        continue;
      }
      if (expected.partial) partialMatches++;
      else common++;
      items.delete(item.id);
      // Rust-to-Rust cold rejoin must preserve even unconsumed values exactly.
      const creation = creationEvidence(expected,item,stock.original ? timing.get(item.id) : undefined);
      creationTimes.push(creation);
      for (const key of expected.partial ? Object.keys(expected.fields) : new Set([...Object.keys(expected.fields),...Object.keys(item.fields)])) {
        if (expected.fields[key] === item.fields[key]) continue;
        rawByField[key] = (rawByField[key] ?? 0)+1;
        if (key === "creation_time" && creation.rule === "unused") continue;
        byField[key] = (byField[key] ?? 0)+1;
        changes.push({id:item.id, field:key, stock:expected.fields[key], rust:item.fields[key]});
      }
    }
    missing.push(...items.values());
  }
  const count = (a: typeof stock) => a.snapshots.reduce((n,s) => n+s.items.length,0);
  const unknown = (a: typeof stock) => a.snapshots.reduce((n,s) => n+s.unknown.length,0);
  const partial = stock.snapshots.reduce((n,s) => n+s.items.filter(item => item.partial).length,0);
  const saved = {equipped,bag,recipes};
  const undelivered = equipped+bag+recipes-count(rust)-rust.outside.length;
  if (!unknown(rust) && rust.snapshots.some(s => s.items.length !== (s.equipped ? equipped : bag+recipes)))
    problems.push("restored and delivered section sizes differ");
  if (undelivered && !unknown(rust)) problems.push("restored and delivered totals differ");
  const status = problems.length || changes.length || extra.length || (missing.length && !unknown(rust))
    ? "different" : partial || unknown(stock) || unknown(rust) ? "incomplete" : "observed-match";
  return {status, saved, order, undelivered, readable:count(stock)-partial, partial, partialMatches, delivered:count(rust), common,
    unreadable:{stock:unknown(stock),rust:unknown(rust)}, problems, missing, extra, unverified, changes, byField,
    rawByField, creationTimes, rust};
}

export function restoreInputs(args: string[], command: "inventory" | "world") {
  const [file,...options] = args;
  const flags = new Map<string,string>();
  for (let i=0; i<options.length; i+=2) {
    const key = options[i];
    if (!["--save","--profile","--content","--supplement","--game-ini","--actor-defaults"].includes(key) || flags.has(key) || !options[i+1])
      throw Error("Invalid " + command + " option " + key);
    flags.set(key,resolve(root,options[i+1]));
  }
  const save = flags.get("--save");
  if (!file || !save) throw Error(command + " requires a decoded recording and --save <world.ark>");
  let profile = flags.get("--profile");
  if (!profile) {
    const profiles = readdirSync(dirname(save)).filter(n => /\.arkprofile$/i.test(n));
    if (profiles.length !== 1) throw Error("Specify --profile for the recorded survivor");
    profile = join(dirname(save),profiles[0]);
  }
  const content = flags.get("--content") ?? detectContentDir();
  if (!content || !statSync(content).isDirectory()) throw Error("Specify --content <Content-directory>");
  const text = readFileSync(resolve(root,file),"utf8");
  return {text, fixture:{save:readFileSync(save), profile:readFileSync(profile), content,
    actorDefaults:flags.has("--actor-defaults") ? readFileSync(flags.get("--actor-defaults")!) : undefined,
    gameIni:flags.has("--game-ini") ? readFileSync(flags.get("--game-ini")!) : undefined, supplement:flags.get("--supplement")}};
}

export async function offlineInventory(args: string[], onReport?: (file:string) => void, prepared?:string) {
  const begin = performance.now();
  const {text,fixture} = restoreInputs(args,"inventory");
  const ref = inventoryReference(text);
  const inputs = ref.requests.map(r => [r.bag,r.first].join(" ")).join("\n");
  const {dir,binary,output,evidence} = await runOffline(text, inputs, begin, {...fixture, mods:ref.mods}, prepared);
  inspectItems(binary,ref);
  const result = compareInventory(ref,output);
  const packages = output.split(/\r?\n/).filter(s => s.startsWith("package ")).map(s => s.slice(8)).sort();
  if (fixture.supplement && !packages.length) throw Error("Missing package verification");
  const bootMs = Object.fromEntries(Array.from(output.matchAll(/^phase (\w+) ([\d.]+)\r?$/gm),
    ([,name,ms]) => [name,Number(ms)]));
  const totalMs = performance.now()-begin;
  const scope = "Initial inventory membership, relative order of shared IDs, observed fields and response boundaries. Creation times use saved overrides and mounted class defaults. Same survivor does not establish identical save time or assets.";
  writeFileSync(join(dir,"report.json"), JSON.stringify({scope,totalMs,bootMs,packages,...evidence,...ref,...result},null,2)+"\n");
  onReport?.(join(dir,"report.json"));
  console.log(result.status, result.common,"of",result.readable,"readable original items inside the corresponding response.",
    result.partialMatches,"of",result.partial,"additional item IDs from partial messages.",result.unreadable,"undecoded rows.",result.unverified.length,"unconfirmed additions.");
  console.log("Restored",result.saved,"delivered",result.delivered,"missing",result.missing.length,"extra",result.extra.length);
  console.log("Shared item order",result.order);
  console.log(result.problems,"raw",result.rawByField,"compared",result.byField,scope);
  console.log("ms",evidence.timesMs,"total",totalMs,dir);
  return result.status === "different" ? 1 : result.status === "incomplete" ? 2 : 0;
}
