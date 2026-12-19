// Run each independent offline comparison from one immutable recording.
// Never use the embedded decoded events of an older decoder as evidence.
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { detectContentDir } from "./rust-loop.ts";
import { offlineInventory } from "./offline-inventory.ts";
import { buildOffline, fingerprintAdapter, offlineEffects } from "./offline-effects.ts";
import { offlineWorld } from "./offline-world.ts";
import { offlineMovement } from "./offline-movement.ts";
import { restoredWeapons } from "./offline-restored-weapons.ts";

const root = resolve(import.meta.dir,"..");
const digest = (data:Buffer) => new Bun.CryptoHasher("sha256").update(data).digest("hex");
const fingerprint = (file:string) => digest(readFileSync(file));
export const offlineUsage = "openark stock-compare offline <raw.jsonl> --save <world.ark> --physics <content-or-physnav> [--profile <survivor.arkprofile>] [--content <Content-directory>] [--supplement <missing-base-packages>]";

export function recordedPackets(text:string) {
  const packets:string[] = [];
  const dirs = new Set<string>();
  for (const [i,line] of text.split("\n").entries()) {
    if (!line.trim()) continue;
    const row = JSON.parse(line);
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
type Compare = (report:(file:string)=>void) => number;

export function compareAll(checks:Record<string,Compare>, capture:string) {
  const runs:Run[] = [];
  let adapter:string|undefined, save:string|undefined, profile:string|undefined;
  for (const [name,compare] of Object.entries(checks)) {
    let report:string|undefined;
    try {
      const code = compare(file => { report = file; });
      if (!report || ![0,1,2].includes(code)) throw Error("No verified report");
      const evidence = JSON.parse(readFileSync(report,"utf8"));
      if (evidence.capture !== capture || !evidence.adapter || (adapter && adapter !== evidence.adapter))
        throw Error("Recording or Rust adapter differs between checks");
      adapter = evidence.adapter;
      if (name === "inventory" || name === "world" || name === "restoredWeapons" || name.startsWith("restart-")) {
        if (!evidence.save || !evidence.profile || (save && save !== evidence.save) ||
            (profile && profile !== evidence.profile)) throw Error("Different save or survivor");
        save = evidence.save;
        profile = evidence.profile;
      }
      runs.push({name,code,report,reportHash:fingerprint(report)});
    } catch (err) {
      runs.push({name,code:2,report,error:String(err)});
    }
  }
  const code = !runs.length || runs.some(r => r.code === 2) ? 2 : runs.some(r => r.code === 1) ? 1 : 0;
  return {code,adapter,save,profile,runs};
}

export function offlineSuite(args:string[], loop?: (path:string)=>void) {
  const start = performance.now();
  const [raw,...rest] = args;
  const opts = new Map<string,string>();
  for (let i=0; i<rest.length; i+=2) {
    const k = rest[i], v = rest[i+1];
    if (!["--save","--profile","--physics","--content","--supplement"].includes(k) || !v || v.startsWith("--") || opts.has(k))
      throw Error(offlineUsage);
    opts.set(k,resolve(root,v));
  }
  const physics = opts.get("--physics");
  if (!raw || !physics || !opts.has("--save")) throw Error(offlineUsage);
  opts.delete("--physics");
  const original = readFileSync(resolve(root,raw));
  const packets = recordedPackets(original.toString("utf8"));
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
  const content = opts.get("--content") ?? detectContentDir();
  const decoded = Bun.spawnSync([tool,"redecode","--in",snapshot,"--out",file,"--packets"], {
    cwd:root,stdout:"pipe",stderr:"pipe",timeout:300000,
    env:content ? {...process.env,OPENARK_CONTENT_DIR:content} : process.env,
  });
  if (decoded.exitCode !== 0 || fingerprint(tool) !== decoder)
    throw Error("Packet decoder failed or changed " + decoded.stderr.toString().slice(-500));
  const capture = fingerprint(file);
  const inputs = [file,...Array.from(opts).flat()];
  // Build once per suite. Re-entering Cargo for every check can wait behind
  // unrelated builds, or compare a different revision halfway through.
  const binary = buildOffline(dir);
  const adapter = fingerprintAdapter(binary);
  const result = compareAll({
    inventory: report => offlineInventory(inputs,report,binary),
    world: report => offlineWorld(inputs,report,binary),
    movement: report => offlineMovement(file,physics,report,binary),
    effects: report => offlineEffects(file,report,binary),
    restoredWeapons: report => restoredWeapons(inputs,report,binary,loop ? "final" : undefined),
    ...(loop ? {
      "restart-changed": (publish:(path:string)=>void) => restoredWeapons(inputs,publish,binary,"changed"),
      "restart-holstered": (publish:(path:string)=>void) => restoredWeapons(inputs,publish,binary,"holstered"),
    } : {}),
  },capture);
  if (fingerprintAdapter(binary) !== adapter || (result.adapter && result.adapter !== adapter)) {
    result.code = 2;
    result.runs.push({name:"adapter",code:2,error:"Rust adapter changed during suite"});
  }
  const summary = {scope:"Observed fields only. Independent replays, no shared clock or whole-session claim.",
    raw:digest(original),packets:packets.length,decoder,capture,restarts:!!loop,...result,totalMs:performance.now()-start};
  const path = join(dir,"report.json");
  writeFileSync(path,JSON.stringify(summary,null,2)+"\n");
  for (const run of result.runs) console.log(run.name,["observed match","different","incomplete"][run.code],run.error ?? "");
  console.log("Combined evidence",path);
  loop?.(path);
  return result.code;
}
