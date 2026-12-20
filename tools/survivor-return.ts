// Real rig proof: bun.exe tools/survivor-return.ts <pinned-case> <private-route.json>
// The case must have a joined stock recording with the default server settings.
import {basename,dirname,join,resolve} from "node:path";
import {copyFileSync,existsSync,mkdtempSync,readFileSync,unlinkSync,writeFileSync} from "node:fs";
import {down,freeVramMiB,install,jonPids,openarkArgs,rigPid,up} from "./accept/rig.ts";
import {assertJoinable,goldbergSteamId,verifiedClonePort} from "./accept/identity.ts";
import {presenceLine} from "./play/instances.ts";
import {main as rustLoop,readState,removeState,saveFingerprint,serverBinPath,type LoopState} from "./rust-loop.ts";
import {withRecordingSlot} from "./net.ts";
import {openedStructure,requireStack,transferRoute,transferStack,visitContainer,type Stack} from "./net-transfer.ts";

const root=resolve(import.meta.dir,"..");
const sha=(path:string)=>new Bun.CryptoHasher("sha256").update(readFileSync(path)).digest("hex");
const json=(file:string)=>JSON.parse(readFileSync(file,"utf8"));
const local=(port:number)=>"127.0.0.1:"+port;
const companion=join(root,"target/fast/examples/survivor_return.exe");

function command(args:string[],timeout=120000) {
  const p=Bun.spawnSync(args,{cwd:root,stdout:"pipe",stderr:"pipe",timeout});
  if (p.exitCode!==0) throw Error(basename(args[0])+" failed "+p.stderr.toString().slice(-400));
  return p.stdout.toString().trim();
}

function closed() {
  if (!/^ark closed\b/i.test(presenceLine()) || jonPids().length) throw Error("Personal game must be closed");
}

function shutdown(s:LoopState) {
  if (readState(root)?.pid!==s.pid || !Number.isSafeInteger(s.ports.rcon)) throw Error("Clone changed");
  verifiedClonePort(local(s.ports.query));
  command(["powershell.exe","-NoProfile","-Command",
    `$ErrorActionPreference="Stop"; Get-NetTCPConnection -State Listen -LocalAddress 127.0.0.1 -LocalPort ${s.ports.rcon} -OwningProcess ${s.pid} | Out-Null`]);
  command([companion,"shutdown",String(s.ports.rcon)]);
  command(["watch-run","wait","--pid",String(s.pid),"--exit","--max","90s"]);
  if (readState(root)?.pid!==s.pid) throw Error("Lost clone ownership");
  removeState(root);
  const log=readFileSync(s.logPath,"utf8");
  if (!log.includes("ark-server [pass]") || !log.includes("reparse_byte_identical=true"))
    throw Error("Missing verified shutdown save");
}

async function run(id:string, routeFile:string) {
  if (!/^[a-z0-9_-]+$/.test(id) || !routeFile) throw Error("Expected pinned case and route");
  const {paths,hashes}=json(join(root,"target/survivor-loop/cases",id+".json"));
  const plan=transferRoute(readFileSync(routeFile,"utf8"));
  const start=json(join(dirname(paths.raw),"start.json"));
  if (!["rig-1","rig-2"].includes(start.slot) || paths.gameIni || start.gameIni ||
      !Array.isArray(start.mods) || !start.mods.every((m:unknown)=>typeof m==="string" && /^[1-9]\d+$/.test(m)) ||
      basename(paths.save)!=="TheIsland.ark" || sha(paths.raw)!==hashes.raw ||
      sha(paths.save)!==hashes.save || sha(paths.profile)!==hashes.profile ||
      start.save!==hashes.save || start.profile!==hashes.profile) throw Error("Invalid or changed fixture");
  const original=saveFingerprint(paths.save);
  const dir=mkdtempSync(join(root,"target/survivor-loop/return-"));
  console.log("Private evidence",dir);
  command(["cargo.exe","build","--offline","--manifest-path","games/evolved/ark-server/Cargo.toml",
    "--profile","fast","--bin","ark-server","--example","survivor_return"],600000);
  const server=sha(serverBinPath(root));
  const inspect=(file:string)=>command([companion,file,plan.item]).split(" ");
  const [pawn,actor,quantity,membership]=inspect(paths.save);
  if (!pawn.startsWith("PlayerPawn") || !actor || membership!=="1" || !Number.isSafeInteger(+quantity) || +quantity<=0)
    throw Error("Missing initial player stack");
  await withRecordingSlot(start.slot,"survivor-return",async lease=>{
    const {slot}=lease;
    const loader=join(lease.paths.win64,"d3d11.dll");
    const old=existsSync(loader)?readFileSync(loader):null;
    closed();
    if (goldbergSteamId(lease.paths.dir)+".arkprofile"!==basename(paths.profile) || rigPid(slot))
      throw Error("Wrong rig identity or busy client");
    let launched=false;
    try {
      install(lease);
      closed();
      if (rigPid(slot) || (freeVramMiB()??0)<512) throw Error("Rig unavailable");
      launched=true;
      const pid=up(lease,900);
      const game=(...args:string[])=>{
        lease.assertValid();
        if (rigPid(slot)!==pid) throw Error("Recording client changed");
        if (jonPids().length) closed();
        const pass=["game",...args,"--pid",String(pid)];
        assertJoinable(lease.paths.dir,pass);
        const {cmd,env}=openarkArgs(pass,lease);
        const call=Bun.spawnSync(cmd,{env:{...process.env,...env},stdout:"pipe",stderr:"pipe",
          timeout:args[0]==="join"?940000:150000});
        if(call.exitCode!==0) throw Error(args[0]+" failed "+call.stderr.toString().slice(-320));
        return call.stdout.toString();
      };
      let source=paths.save;
      let expected:Stack|undefined;
      let structure:string|undefined;
      for(const phase of ["deposit","withdraw","verify"] as const) {
        const trace=join(dir,phase+".jsonl");
        const fingerprint=saveFingerprint(source);
        if(await rustLoop(["serve","--fresh-save","--no-build","--from-save",source,
          "--content",paths.content,"--trace",trace,...(start.mods.length?["--mods",start.mods.join(",")]:[])]))
          throw Error("Isolated boot failed");
        const s=readState(root);
        if(!s?.savePath || s.tracePath!==trace || s.savePath===source) throw Error("Wrong scratch server");
        try {
          if (s.fixture?.sha256!==fingerprint.sha256) throw Error("Fresh boot changed starting bundle");
          if (!s.binPath || sha(s.binPath)!==server) throw Error("Server changed between boots");
          console.log(phase,"joining clone",s.pid);
          game("join",local(s.ports.query),"--wait","--timeout","900");
          game("spawn","--timeout","120");
          // A restored pawn can become controllable before the server even
          // opens the nearby structure channels. Wait for the actual export.
          const target=plan.actor.replace(/_C$/,"");
          command(["watch-run","wait","--log",trace,"--until",'"kind":"actor_open".*path='+target+'(_| )',"--max","120s"],130000);
          console.log(phase,"visiting container");
          const stack=visitContainer(plan,game,pos=>console.log(phase,"position",pos.join(",")));
          command(["watch-run","wait","--log",trace,"--until",'"kind":"remote_inventory".*-'+Buffer.from(plan.actor+"\0").toString("hex"),"--max","15s"]);
          const opened=openedStructure(readFileSync(trace,"utf8"),plan.actor);
          console.log(phase,"opened",opened,stack.actor,stack.owner,stack.quantity);
          if (structure && opened!==structure) throw Error("Opened a different structure after restart");
          structure=opened;
          if (expected) requireStack(stack,{...expected,actor:stack.actor},"on rejoin");
          if (stack.quantity!==Number(quantity)) throw Error("Initial count differs from save");
          expected=phase==="verify"?stack:transferStack(plan,game,stack,phase);
          console.log(phase,"client confirmed owner",expected.owner);
          game("disconnect","--timeout","120");
          game("wait","menu","--timeout","120");
        } finally {
          shutdown(s);
          copyFileSync(s.logPath,join(dir,phase+".log"));
        }
        source=s.savePath;
        const [cls,name,qty,links,savedStructure]=inspect(source);
        if (openedStructure(readFileSync(trace,"utf8"),plan.actor)!==structure || qty!==quantity || links!=="1" ||
            (phase==="deposit" ? cls!==plan.actor || savedStructure!==structure : cls!==pawn || name!==actor))
          throw Error("Saved ownership or count changed after "+phase);
        writeFileSync(join(dir,phase+".json"),JSON.stringify({phase,pid:s.pid,server,structure,actor:expected.actor,owner:expected.owner,
          quantity:expected.quantity,source,initial:fingerprint,final:saveFingerprint(source)}));
        console.log(phase,"one saved stack and one inventory link");
      }
    } finally {
      if (launched && rigPid(slot)) {closed();down(lease);}
      if (!rigPid(slot)) {
        if (old) writeFileSync(loader,old);
        else if (existsSync(loader)) unlinkSync(loader);
      }
      if(saveFingerprint(paths.save).sha256!==original.sha256) throw Error("Source bundle changed");
    }
  });
}

if (import.meta.main) await run(process.argv[2]??"",process.argv[3]??"");
