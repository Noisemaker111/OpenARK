// Run each independent offline comparison from one immutable recording.
// Never use the embedded decoded events of an older decoder as evidence.
import { appendFileSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { availableParallelism, freemem } from "node:os";
import { detectContentDir } from "./rust-loop.ts";
import { offlineInventory, restoreInputs } from "./offline-inventory.ts";
import { buildOffline, fingerprintAdapter, offlineEffects } from "./offline-effects.ts";
import { offlineWorld } from "./offline-world.ts";
import { offlineMovement } from "./offline-movement.ts";
import { restoredWeapons } from "./offline-restored-weapons.ts";
import { offlineProjectile, hasProjectile } from "./offline-projectile.ts";

const root = resolve(import.meta.dir,"..");
const digest = (data:Buffer) => new Bun.CryptoHasher("sha256").update(data).digest("hex");
const fingerprint = (file:string) => digest(readFileSync(file));
export const offlineUsage = "openark stock-compare offline <raw.jsonl> --save <world.ark> --physics <content-or-physnav> [--profile <survivor.arkprofile>] [--content <Content-directory>] [--supplement <missing-base-packages>] [--game-ini <Game.ini>] [--actor-defaults <actor-defaults.tsv>]";

type FixtureHashes={save:string;profile:string;gameIni?:string};
export function checkRecordingFixture(line:string, hashes:FixtureHashes) {
  const {fixture}=JSON.parse(line);
  if (fixture!==undefined && (fixture?.save!==hashes.save || fixture?.profile!==hashes.profile ||
      fixture?.gameIni!==(hashes.gameIni??null))) throw Error("Recording save, survivor or Game.ini mismatch");
}

export function recordedPackets(text:string, frames?:(line:string)=>void) {
  const packets:string[] = [];
  const dirs = new Set<string>();
  const lines=text.split("\n");
  for (const [i,line] of lines.entries()) {
    if (!line.trim()) continue;
    const row = JSON.parse(line);
    if (row.kind === "stockFrames") {
      const prefix=lines.slice(0,i).join("\n")+"\n";
      if (lines.slice(i+1).some(l=>l.trim()) || row.source!==digest(Buffer.from(prefix)) ||
          typeof row.timeline!=="string" || !row.timeline.trim()) throw Error("Unbound stock frame timeline");
      frames?.(JSON.stringify({kind:"stockFrames",source:row.source,timeline:row.timeline,fixture:row.fixture,layout:row.layout}));
      continue;
    }
    if (row.kind !== "datagram") continue;
    const {t_ms,dir,peer,hex,bytes} = row;
    if (!Number.isSafeInteger(t_ms) || t_ms < 0 || !["C2S","S2C"].includes(dir) ||
        typeof hex !== "string" || !/^(?:[0-9a-f]{2})+$/i.test(hex) || bytes !== hex.length/2)
      throw Error("Invalid datagram at line " + (i+1));
    packets.push(JSON.stringify({kind:"datagram",t_ms,dir,peer,hex,bytes}));
    dirs.add(dir);
  }
  if (dirs.size !== 2) throw Error("Need raw datagrams in both directions");
  return packets;
}

type Run = {name:string; code:number; report?:string; reportHash?:string; error?:string};
type Compare = (report:(file:string)=>void) => number | Promise<number>;

// Isolated processes share only the decoded source and compiled executable.
// Start the longer restart pairs first, keeping each save before its rejoin.
export async function compareAll(checks:Record<string,Compare>, capture:string, slots=1) {
  const queue=Object.entries(checks).sort(([a],[b])=>Number(b.startsWith("restart") || b==="restoredWeapons")
    - Number(a.startsWith("restart") || a==="restoredWeapons"));
  const completed=new Map<string,Run>();
  async function worker() {
    for (;;) {
      const job=queue.shift();
      if (!job) return;
      const [name,compare]=job;
      let report:string|undefined;
      try {
        const code=await compare(file=>{report=file;});
        if (!report || ![0,1,2].includes(code)) throw Error("No verified report");
        completed.set(name,{name,code,report,reportHash:fingerprint(report)});
      } catch (err) {
        completed.set(name,{name,code:2,report,error:String(err)});
      }
    }
  }
  await Promise.all(Array.from({length:Math.min(slots,queue.length)},worker));
  // Validate in declaration order, regardless of which process finished first.
  const runs:Run[]=[];
  let adapter:string|undefined, save:string|undefined, profile:string|undefined, gameIni:string|undefined, actorDefaults:string|undefined;
  for (const name of Object.keys(checks)) {
    const run=completed.get(name)!;
    const {report}=run;
    if (run.error || !report) {runs.push(run);continue;}
    try {
      const bytes=readFileSync(report);
      if (digest(bytes)!==run.reportHash) throw Error("Changed comparison report");
      const evidence = JSON.parse(bytes.toString("utf8"));
      if (evidence.capture !== capture || !evidence.adapter || (adapter && adapter !== evidence.adapter))
        throw Error("Recording or Rust adapter differs between checks");
      adapter = evidence.adapter;
      if (name === "inventory" || name === "world" || name === "movement" || name === "projectile" || name === "restoredWeapons" || name.startsWith("restart-")) {
        if (!evidence.save || !evidence.profile || (save && save !== evidence.save) ||
            (profile && (profile !== evidence.profile || gameIni !== evidence.gameIni || actorDefaults !== evidence.actorDefaults))) throw Error("Different save, survivor or game settings");
        save = evidence.save;
        profile = evidence.profile;
        gameIni = evidence.gameIni;
        actorDefaults = evidence.actorDefaults;
      }
      runs.push(run);
    } catch (err) {
      runs.push({name,code:2,report,error:String(err)});
    }
  }
  const code = !runs.length || runs.some(r => r.code === 2) ? 2 : runs.some(r => r.code === 1) ? 1 : 0;
  return {code,adapter,save,profile,gameIni,actorDefaults,runs};
}

// A nearby file is insufficient evidence. Use a layout only when the
// pinned trailer binds both its hash and the original packet stream.
export function recordedLayout(raw:string, frames?:string) {
  const expected=frames && JSON.parse(frames).layout;
  if (expected===undefined) return;
  if (typeof expected!=="string" || !/^[a-f0-9]{64}$/.test(expected)) throw Error("Invalid recorded layout hash");
  const data=readFileSync(join(dirname(resolve(root,raw)),"net-layout.txt"));
  if (digest(data)!==expected) throw Error("Changed recorded layout");
  return data;
}

export function decodeRecording(raw:string, content=detectContentDir(), supplement?:string) {
  const original = readFileSync(resolve(root,raw));
  let frames:string|undefined;
  const packets = recordedPackets(original.toString("utf8"),line=>{frames=line;});
  const base = join(root,"target","offline-effects");
  mkdirSync(base,{recursive:true});
  const dir = mkdtempSync(join(base,"suite-"));
  const snapshot = join(dir,"packets.jsonl"), file = join(dir,"stock.decoded.jsonl");
  writeFileSync(snapshot,packets.join("\n")+"\n");
  const windows = process.platform === "win32";
  const target = join(root,"target");
  const tool = join(target,"fast",windows ? "ark-wire-tool.exe":"ark-wire-tool");
  const build = Bun.spawnSync([windows?"cargo.exe":"cargo","build","--offline","--manifest-path",
    "games/evolved/ark-server-net/Cargo.toml","--profile","fast","--bin","ark-wire-tool","--target-dir",target],
    {cwd:root,stdout:"inherit",stderr:"inherit",timeout:900000});
  if (build.exitCode !== 0) throw Error("Cannot build packet decoder");
  const decoder = fingerprint(tool);
  const layout=recordedLayout(raw,frames);
  const table=join(dir,"net-layout.txt");
  if (layout) writeFileSync(table,layout);
  const decoded = Bun.spawnSync([tool,"redecode","--in",snapshot,"--out",file,"--packets",...(layout?["--layout",table]:[])], {
    cwd:root,stdout:"pipe",stderr:"pipe",timeout:300000,
    env:{...process.env,...(content?{OPENARK_CONTENT_DIR:content}:{}),OPENARK_CONTENT_SUPPLEMENT:supplement??""},
  });
  if (decoded.exitCode !== 0 || fingerprint(tool) !== decoder)
    throw Error("Packet decoder failed or changed " + decoded.stderr.toString().slice(-500));
  if (frames) appendFileSync(file,frames+"\n");
  const capture = fingerprint(file);
  return {dir,file,decoder,capture,raw:digest(original),packets:packets.length,frames};
}

export async function offlineSuite(args:string[], loop?: (path:string)=>void) {
  const start = performance.now();
  const [raw,...rest] = args;
  const opts = new Map<string,string>();
  for (let i=0; i<rest.length; i+=2) {
    const k = rest[i], v = rest[i+1];
    if (!["--save","--profile","--physics","--content","--supplement","--game-ini","--actor-defaults"].includes(k) || !v || v.startsWith("--") || opts.has(k))
      throw Error(offlineUsage);
    opts.set(k,resolve(root,v));
  }
  const physics = opts.get("--physics");
  if (!raw || !physics || !opts.has("--save")) throw Error(offlineUsage);
  opts.delete("--physics");
  const {dir,file,capture,frames,...recording} = decodeRecording(raw,opts.get("--content"),opts.get("--supplement"));
  const inputs = [file,...Array.from(opts).flat()];
  if (frames) {
    const {fixture}=restoreInputs(inputs,"world");
    checkRecordingFixture(frames,{save:digest(fixture.save),profile:digest(fixture.profile),
      gameIni:fixture.gameIni && digest(fixture.gameIni)});
  }
  // Build once per suite. Re-entering Cargo for every check can wait behind
  // unrelated builds, or compare a different revision halfway through.
  const binary = buildOffline(dir);
  const adapter = fingerprintAdapter(binary);
  // Peak on the Island save/rejoin was 1.45 GiB per process. Budget 4 GiB
  // per worker plus 8 GiB free for other work. Larger saves can run serially.
  const slots=Math.max(1,Math.min(4,Math.floor(availableParallelism()/4),Math.floor((freemem()/2**30-8)/4)));
  const result = await compareAll({
    inventory: report => offlineInventory(inputs,report,binary),
    world: report => offlineWorld(inputs,report,binary),
    movement: report => offlineMovement(file,physics,report,binary,inputs),
    ...(hasProjectile(readFileSync(file,"utf8")) ? {
      projectile: (report:(path:string)=>void) => offlineProjectile(inputs,report,binary),
    } : {}),
    effects: report => offlineEffects(file,report,binary),
    restoredWeapons: report => restoredWeapons(inputs,report,binary,loop ? "final" : undefined),
    ...(loop ? {
      "restart-changed": (publish:(path:string)=>void) => restoredWeapons(inputs,publish,binary,"changed"),
      "restart-holstered": (publish:(path:string)=>void) => restoredWeapons(inputs,publish,binary,"holstered"),
    } : {}),
  },capture,slots);
  if (fingerprintAdapter(binary) !== adapter || (result.adapter && result.adapter !== adapter)) {
    result.code = 2;
    result.runs.push({name:"adapter",code:2,error:"Rust adapter changed during suite"});
  }
  const summary = {scope:"Observed fields only. Independent replays, no shared clock or whole-session claim.",
    ...recording,capture,restarts:!!loop,slots,...result,totalMs:performance.now()-start};
  const path = join(dir,"report.json");
  writeFileSync(path,JSON.stringify(summary,null,2)+"\n");
  for (const run of result.runs) console.log(run.name,["observed match","different","incomplete"][run.code],run.error ?? "");
  console.log("Combined evidence",path);
  loop?.(path);
  return result.code;
}
