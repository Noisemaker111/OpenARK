// Compare ordered, observable effects of decoded inputs against the current Rust
// handler. Only the inputs go to the adapter. Never treat a slice as a world match.
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { isDeepStrictEqual } from "node:util";

const root = resolve(import.meta.dir, "..");
const useItem = "ServerRequestInventoryUseItem";
type Row = {
  t_ms: number; dir: string; kind: string; name?: string; guid?: number; class?: string;
  args?: Record<string, unknown>; props?: Record<string, unknown>; detail?: string; error?: string;
};
type Request = { line: number; ms: number; name: string; id: string; path: string };
type Effect = { weapon: string | null; item?: string; owner?: boolean; pawn?: boolean; instigator?: boolean; sameTeam?: boolean;
  ammo?: {reserve:number|null; clip:number|null} };
type Step = { input: Request; effects: Effect[] };

export function objectId(s: unknown) {
  if (typeof s !== "string" || !/^guid:\d+$/.test(s)) throw Error("Unresolved object reference");
  const id = Number(s.slice(5));
  if (id > 0xffffffff) throw Error("Invalid object reference");
  return id;
}

export function itemId(value: unknown) {
  const pair = typeof value === "string"
    ? /item_id1: (\d+), item_id2: (\d+)/.exec(value)?.slice(1).map(Number)
    : value;
  if (!Array.isArray(pair) || pair.length !== 2 || !pair.every(n => Number.isInteger(n) && n >= 0 && n <= 0xffffffff))
    throw Error("Missing or invalid item identity");
  if (!pair[0] && !pair[1]) throw Error("Null item identity");
  return pair.join(" ");
}

function requireFists(effects: Effect[]) {
  const last = effects.at(-1);
  if (last?.weapon !== "WeapFists_C" || !last.owner || !last.pawn || !last.instigator)
    throw Error("Requires an observed fists baseline linked to the player");
}

// References can be sent before the corresponding spawn. Resolve them at
// the end of each action window, without looking into subsequent actions.
class Observations {
  constructor(private compareAmmo = false) {}
  actors = new Map<number, { name: string; fields: Record<string, unknown> }>();
  transitions: number[] = [];
  current?: number;
  team?: number;
  observe(e: Row, pawn: number | undefined) {
    if (e.dir !== "S2C" || !e.guid) return;
    if (e.kind === "spawn" && e.class) this.actors.set(e.guid, { name: e.class, fields: {} });
    if (e.kind !== "props" || !e.props) return;
    const actor = this.actors.get(e.guid);
    if (actor) Object.assign(actor.fields, e.props);
    if (e.guid === pawn && typeof e.props.TargetingTeam === "number") this.team = e.props.TargetingTeam;
    if (e.guid === pawn && "CurrentWeapon" in e.props) {
      const guid = objectId(e.props.CurrentWeapon);
      if (guid !== this.current) this.transitions.push(guid);
      this.current = guid;
    }
  }
  effects(pawn: number): Effect[] {
    return this.transitions.splice(0).map(id => {
      if (id === 0) return { weapon: null };
      const actor = this.actors.get(id);
      if (!actor) throw Error("Unresolved weapon spawn " + id);
      const { name, fields } = actor;
      const linked = (key: string) => fields[key] === "guid:" + pawn;
      const count = (key:string) => {
        if (!Object.hasOwn(fields,key)) return null;
        const n = fields[key];
        if (typeof n !== "number" || !Number.isSafeInteger(n)) throw Error("Invalid "+key);
        return n;
      };
      return { weapon: name, owner: linked("Owner"), pawn: linked("MyPawn"), instigator: linked("Instigator"),
        ...(this.compareAmmo ? {ammo:{reserve:count("CurrentAmmo"),clip:count("CurrentAmmoInClip")}} : {}),
        sameTeam: this.team !== undefined && this.team === fields.TargetingTeam,
        item: fields.AssociatedItemNetInfo === undefined ? undefined : itemId(fields.AssociatedItemNetInfo) };
    });
  }
}

export function extractEffects(text: string, restored = false) {
  const trace = new Observations(restored);
  const items = new Map<string, string>();
  const inputs: Record<string, number> = Object.create(null);
  const steps: Step[] = [];
  let baseline: Effect[] = [];
  const undecoded: Record<string, number> = Object.create(null);
  const unresolved = new Set<number>();
  let pawn: number | undefined, controller: number | undefined, inventory: number | undefined;
  let first = 0, pending: Request | undefined;
  const finish = () => {
    if (!pending || !pawn) return;
    const effects = trace.effects(pawn);
    const last = effects.at(-1);
    if (!last || !last.owner || !last.pawn || !last.instigator || !last.sameTeam ||
        (pending.name === "ServerGiveDefaultWeapon" && last.weapon !== "WeapFists_C") ||
        (last.weapon !== "WeapFists_C" && last.item !== pending.id))
      throw Error("No attributable weapon response for input at line " + pending.line);
    steps.push({ input: pending, effects });
  };
  for (const [index, line] of text.split("\n").entries()) {
    if (!line.trim()) continue;
    const e: Row = JSON.parse(line);
    if (e.kind === "raw_undecoded" || e.error) {
      const key = e.dir + " " + (e.class ?? "unknown");
      undecoded[key] = (undecoded[key] ?? 0) + 1;
      if (e.guid && (e.dir === "C2S" || !e.error?.startsWith("RPC decode failed")))
        unresolved.add(e.guid);
      if (e.guid === pawn || e.name === useItem || e.dir === "C2S" && (!e.guid || e.guid === controller))
        throw Error("Undecoded player input or pawn at line " + (index + 1));
      continue;
    }
    if (e.kind === "props" && e.dir === "S2C" && e.class?.startsWith("PlayerPawn") && e.props?.Controller !== undefined) {
      const id = objectId(e.props.Controller);
      if (id && !controller) { controller = id; pawn = e.guid; }
      else if ((id && id === controller && pawn !== e.guid) || (e.guid === pawn && id !== controller))
        throw Error("Pawn changed in reference");
    }
    trace.observe(e, pawn);
    if (e.kind !== "rpc") continue;
    if (e.dir === "S2C" && e.name === "ClientRemoveActorItem" && e.guid === controller) {
      items.delete(objectId(e.args?.forInventory) + ":" + itemId(e.args?.ItemId));
    }
    if (e.dir === "S2C" && e.name === "ClientAddActorItem" && e.guid === controller) {
      const path = /(?:^|;)item_path=(\/Game\/[\w/]+\.\w+_C)(?:;|$)/.exec(e.detail ?? "")?.[1];
      if (path && e.args?.ItemInfo) {
        const key = objectId(e.args.forInventory) + ":" + itemId(e.args.ItemInfo);
        if (items.has(key) && items.get(key) !== path) throw Error("Conflicting item identity");
        items.set(key, path);
      }
    }
    if (e.dir !== "C2S" || !e.name) continue;
    inputs[e.name] = (inputs[e.name] ?? 0) + 1;
    if (e.name === "ServerAcknowledgePossession" && pawn && objectId(e.args?.P) !== pawn)
      throw Error("Possession does not match observed pawn");
    const holster = restored && e.name === "ServerGiveDefaultWeapon";
    if (e.name !== useItem && !holster) continue;
    if (!pawn || e.guid !== (holster ? pawn : controller) || !Number.isSafeInteger(e.t_ms))
      throw Error("Unresolved player or timestamp");
    if (pending) finish();
    else {
      first = e.t_ms;
      baseline = trace.effects(pawn);
      if (!restored) requireFists(baseline);
      else if (!baseline.length || baseline.some(w=>!w.owner || !w.pawn || !w.instigator || !w.sameTeam ||
          (w.weapon !== "WeapFists_C" && !w.item))) throw Error("Unresolved restored weapon");
    }
    const ms = e.t_ms - first + 1;
    if (pending && ms < pending.ms) throw Error("Out-of-order inputs");
    if (holster) {
      pending = {line:index+1,ms,name:e.name,id:"",path:""};
      continue;
    }
    const inv = objectId(e.args?.InventoryComp);
    if (!inv || inventory !== undefined && inv !== inventory) throw Error("Inventory changed in reference");
    inventory = inv;
    const id = itemId(e.args?.ItemId);
    const path = items.get(inv + ":" + id);
    if (!path) throw Error("Missing pre-action item evidence at line " + (index + 1));
    pending = { line: index + 1, ms, name: e.name, id, path };
  }
  finish();
  if (!steps.length) throw Error("No supported item-use requests in decoded capture");
  if ([pawn, controller, inventory].some(id => id !== undefined && unresolved.has(id)))
    throw Error("Undecoded player or inventory data");
  const skippedInputs = Object.values(inputs).reduce((sum, n) => sum + n, 0) - steps.length;
  return { inputs, steps, skippedInputs, undecoded, inventory, baseline, pawn };
}

// Timers complete between requests. Keep the original receipts, then
// associate each timed change with its pending selection, even if a view
// request arrived in between. No reference response time enters the replay.
export function actionWindows(text:string, actions:{ms:number;command:string}[], cycleSize?:number) {
  const lines:string[] = [], timers:number[] = [], cyclesMs:number[] = [];
  let pending:number|undefined, timer:number|undefined, next=0, previous=0;
  let batch:string[] = [];
  for (const line of text.trim().split(/\r?\n/)) {
    if (!line) continue;
    if (line.startsWith("cycle ")) {
      const ns=Number(line.slice(6));
      if (!cycleSize || batch.length || timer!==undefined || pending===undefined ||
          next!==(cyclesMs.length+1)*cycleSize || !/^cycle \d+$/.test(line) || !Number.isSafeInteger(ns) || ns<=0)
        throw Error("Unexpected cycle receipt");
      lines.push("end "+pending);
      pending=undefined;
      cyclesMs.push(ns/1e6);
    } else if (line.startsWith("timer ")) {
      if (batch.length || timer!==undefined || pending===undefined || !/^timer \d+$/.test(line))
        throw Error("Unexpected switch timer");
      timer=Number(line.slice(6));
    } else if (line.startsWith("end ")) {
      const ms=Number(line.slice(4));
      if (!Number.isSafeInteger(ms) || ms<previous) throw Error("Invalid action clock");
      previous=ms;
      if (timer!==undefined) {
        if (timer!==ms || timers.at(-1)===ms) throw Error("Unexpected timer receipt");
        timers.push(ms);
        timer=undefined;
      } else {
        const action=actions[next++];
        if (!action || action.ms!==ms) throw Error("Unexpected action receipt");
        if (!action.command.startsWith("view ") && !action.command.startsWith("release ")) {
          if (pending!==undefined) lines.push("end "+pending);
          pending=ms;
        }
      }
      lines.push(...batch);
      batch=[];
    } else if (line.startsWith("event ")) batch.push(line);
    else throw Error("Unexpected action output");
  }
  if (next!==actions.length || batch.length || timer!==undefined ||
      (cycleSize ? cyclesMs.length*cycleSize!==next || pending!==undefined : pending===undefined))
    throw Error("Missing action receipt");
  if (pending!==undefined) lines.push("end "+pending);
  return {lines,timers,cyclesMs};
}

export function decodeReplay(output: string, steps: Step[], restoredBaseline?: Effect[]) {
  if (!restoredBaseline && output.includes("\ntimer ")) {
    const parts=output.split(/^end 0\r?$/m);
    if (parts.length!==2) throw Error("Missing initial flush");
    const {lines}=actionWindows(parts[1],steps.map(({input})=>({ms:input.ms,command:input.name})));
    output=parts[0]+"end 0\n"+lines.join("\n");
  }
  const trace = new Observations(restoredBaseline !== undefined);
  let pawn = 0, initial = false;
  const observed: Effect[][] = [];
  for (const line of output.trim().split(/\r?\n/)) {
    if (line.startsWith("pawn ")) {
      if (pawn || !/^pawn [1-9]\d*$/.test(line)) throw Error("Invalid replay pawn");
      pawn = objectId("guid:" + line.slice(5));
    }
    else if (line.startsWith("event ")) {
      if (!pawn || (initial && observed.length === steps.length)) throw Error("Unexpected replay event");
      const e: Row = JSON.parse(line.slice(6));
      if (e.error || e.kind === "raw_undecoded") throw Error(e.error ?? "Undecoded Rust output");
      trace.observe(e, pawn);
    } else if (line.startsWith("end ")) {
      const ms = Number(line.slice(4));
      if (!pawn || ms !== (initial ? steps[observed.length]?.input.ms : 0)) throw Error("Replay receipt mismatch");
      const effects = trace.effects(pawn);
      if (initial) observed.push(effects);
      else if (restoredBaseline) restoredBaseline.push(...effects);
      else requireFists(effects);
      initial = true;
    } else if (line) throw Error("Unexpected adapter output");
  }
  if (!initial || observed.length !== steps.length || trace.transitions.length) throw Error("Incomplete replay");
  return observed;
}

export function compareEffects(steps: Step[], observed: Effect[][]) {
  if (!steps.length || observed.length !== steps.length) throw Error("Incomplete comparison");
  return steps.flatMap(({input, effects}, i) =>
    isDeepStrictEqual(effects, observed[i]) ? [] : [{ line: input.line, expected: effects, actual: observed[i] }]);
}

// Use files in per-run scratch space for both directions. A long movement
// stream can fill the Windows output pipe before the writer finishes stdin.
type Fixture = {gameIni?:Buffer; actorDefaults?:Buffer; save: Buffer; profile: Buffer; content:string; mods:string[]; supplement?:string; rejoinRequests?:string; movementPhysics?:string};
export function buildOffline(dir:string): string {
  // A compiler helper can keep an inherited pipe open after Cargo exits on Windows.
  const artifacts = join(dir, "cargo.jsonl");
  const build = Bun.spawnSync([process.platform === "win32" ? "cargo.exe" : "cargo", "build", "--offline",
    "--manifest-path", "games/evolved/ark-server/Cargo.toml", "--profile", "fast", "--example", "offline_effects",
    "--message-format=json-render-diagnostics"], { cwd: root, stdout: Bun.file(artifacts), stderr: "inherit" });
  if (build.exitCode !== 0) throw Error("Offline adapter build failed in " + dir);
  const binary: string | undefined = readFileSync(artifacts, "utf8").trim().split("\n").map(line => JSON.parse(line))
    .find(x => x.target?.name === "offline_effects" && x.executable)?.executable;
  rmSync(artifacts);
  if (!binary) throw Error("No replay executable");
  return binary;
}

export const fingerprintAdapter = (file:string) =>
  new Bun.CryptoHasher("sha256").update(readFileSync(file)).digest("hex");

export async function runOffline(text: string, rows: string, start: number, source?: string | Fixture, prepared?:string) {
  const inventory = typeof source === "object" ? source : undefined;
  const physics = typeof source === "string" ? source : undefined;
  const base = join(root, "target", "offline-effects");
  mkdirSync(base, {recursive: true});
  const dir = mkdtempSync(join(base, "run-"));
  const buildStart = performance.now();
  const binary = prepared ?? buildOffline(dir);
  const adapter = fingerprintAdapter(binary);
  const scratch = join(dir, "scratch");
  mkdirSync(scratch);
  const replayStart = performance.now();
  const stdin = join(scratch, "inputs.txt");
  const stdout = join(dir, "rust.txt");
  const resources:{cpuMs:number;peakBytes:number}[]=[];
  let restart: {output:string; save:string; profile:string; ms:number} | undefined;
  try {
    if (inventory) {
      writeFileSync(join(scratch, "fixture.ark"), inventory.save);
      writeFileSync(join(scratch, "survivor.arkprofile"), inventory.profile);
    }
    writeFileSync(stdin, rows + "\n");
    const cmd = inventory ? [binary,inventory.movementPhysics?"--movement":"--inventory",inventory.content,
      ...(inventory.movementPhysics?[inventory.movementPhysics]:[]),
      ...(inventory.supplement ? ["--supplement", inventory.supplement] : []), ...inventory.mods] : physics ? [binary,physics] : [binary];
    const launch = async (cwd:string, input:string, output:string, checkpoint:boolean) => {
      // Both processes must read the same server rates. The rejoin starts
      // with only the newly published survivor data and the pinned settings.
      if (inventory?.gameIni || inventory?.actorDefaults) {
        mkdirSync(join(cwd,"config"),{recursive:true});
        if (inventory.gameIni) writeFileSync(join(cwd,"config","Game.ini"), inventory.gameIni);
        if (inventory.actorDefaults) writeFileSync(join(cwd,"config","actor-defaults.tsv"), inventory.actorDefaults);
      }
      const argv = checkpoint ? [...cmd.slice(0,3),"--checkpoint",...cmd.slice(3)] : cmd;
      const replay = Bun.spawn(argv, {cwd, stdin: Bun.file(input), stdout: Bun.file(output),
        stderr:"pipe", timeout: physics || inventory ? 180000 : 30000, env: {...process.env, OPENARK_NO_STEAM_MASTER:"1",
          OPENARK_PHYSICS_CACHE_DIR:join(base,"physics")}});
      const [code,stderr]=await Promise.all([replay.exited,new Response(replay.stderr).text()]);
      if (code !== 0) throw Error("Rust replay failed: " + stderr.slice(-500));
      const usage=replay.resourceUsage();
      if (usage) resources.push({cpuMs:Number(usage.cpuTime.total)/1000,peakBytes:usage.maxRSS});
    };
    await launch(scratch,stdin,stdout,!!inventory?.rejoinRequests);
    if (inventory?.rejoinRequests) {
      // Fresh process, fresh session. Only the server's published files and
      // the inventory requests travel across this boundary.
      const cwd = join(scratch,"rejoin");
      const profiles = readdirSync(cwd).filter(name=>name.endsWith(".arkprofile"));
      if (profiles.length !== 1) throw Error("Expected one newly saved profile");
      const save = fingerprintAdapter(join(cwd,"fixture.ark"));
      const profile = fingerprintAdapter(join(cwd,profiles[0]));
      const output = join(dir,"rejoin.txt");
      writeFileSync(stdin, inventory.rejoinRequests+"\n");
      const then = performance.now();
      await launch(cwd,stdin,output,false);
      restart = {save,profile,ms:performance.now()-then,output:readFileSync(output,"utf8")};
    }
  } finally {
    rmSync(scratch, {recursive:true, force:true});
  }
  const end = performance.now();
  const digest = (data: string | Buffer) => new Bun.CryptoHasher("sha256").update(data).digest("hex");
  if (fingerprintAdapter(binary) !== adapter) throw Error("Rust adapter changed during replay");
  const output = readFileSync(stdout,"utf8");
  return { dir, binary, output, restart, evidence: {
    responseHash:digest(output), rejoinHash:restart && digest(restart.output),
    ...(inventory ? {save:digest(inventory.save), profile:digest(inventory.profile),
      gameIni:inventory.gameIni && digest(inventory.gameIni), actorDefaults:inventory.actorDefaults && digest(inventory.actorDefaults)} : {}),
    capture: digest(text), adapter, resources,
    timesMs: { extract: buildStart-start, build: replayStart-buildStart, replay: end-replayStart },
  }};
}

export async function offlineEffects(file: string, onReport?: (file:string) => void, prepared?:string) {
  const start = performance.now();
  const text = readFileSync(resolve(root, file), "utf8");
  const { inputs, steps, skippedInputs, undecoded } = extractEffects(text);
  const rows = steps.map(({input: r}) => [r.ms, r.name, r.id, r.path].join(" ")).join("\n");
  const {dir, output, evidence} = await runOffline(text, rows, start, undefined, prepared);
  const observed = decodeReplay(output, steps);
  const differences = compareEffects(steps, observed);
  const report = {
    totalMs: performance.now()-start,
    scope: "Weapon references, owner, instigator, pawn, team and item identity only. Partial replay, no world parity claim.",
    ...evidence, status: differences.length ? "different" : "observed-match",
    inputs, skippedInputs, undecoded, steps, observed, differences,
  };
  writeFileSync(join(dir, "report.json"), JSON.stringify(report,null,2)+"\n");
  onReport?.(join(dir,"report.json"));
  console.log(report.status, differences.length, "different of", steps.length, "weapon actions.", report.scope);
  console.log(skippedInputs, "other requests skipped,", Object.values(undecoded).reduce((a,b) => a+b, 0),
    "undecoded rows in capture. Inventory transfers and ammunition unverified.");
  console.log("ms", report.timesMs, dir);
  return differences.length ? 1 : 0;
}
