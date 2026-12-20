// Preserve the exact starting world and survivor for a joined stock recording.
// The private recording and its boot evidence stay together under target/net.
import {appendFileSync,mkdirSync,readFileSync,writeFileSync} from "node:fs";
import {basename,join,resolve} from "node:path";
import {sshRun,sshPullFile} from "../ark-render/tools/lib/ssh.ts";
import {DEFAULT_VPS_IP} from "../ark-render/tools/lib/env.ts";
import {testmapLineScript} from "../ark-render/tools/vps/testmap.ts";
import {type RigLease,type RigSlotName,slotPaths} from "./accept/lease.ts";
import {goldbergSteamId} from "./accept/identity.ts";
import {bootScript,bootVerdict} from "./parity/steps.ts";
import {hex} from "./parity/cases.ts";
import {transferRoute,type TransferRoute} from "./net-transfer.ts";
import {NET_LAYOUT_DONE,NET_LAYOUT_REQ,NET_LAYOUT_TXT,NET_RECORD_BIN,NET_RECORD_DONE,
  NET_RECORD_REQ,NET_RECORD_STOP,RECORDING_LINE,placeScript,remote,session,testmapAccess,
  convertRecording,probeRecorder,restartRecorder,withRecordingSlot} from "./net.ts";

const root=resolve(import.meta.dir,"..");
const hash=(data:Buffer)=>new Bun.CryptoHasher("sha256").update(data).digest("hex");

export function fixtureInputs(id:string,observer:string,slot:RigSlotName,secs:number) {
  if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test(id) || !/^obs-[a-f0-9]{12}-[a-zA-Z0-9]+$/.test(observer)
      || !Number.isSafeInteger(secs) || secs<1 || secs>600) throw Error("Expected a pinned case, stock observer run name and 1..600 seconds");
  const json=(file:string)=>JSON.parse(readFileSync(file,"utf8"));
  const {paths,hashes}=json(join(root,"target/survivor-loop/cases",id+".json"));
  const dir=join(root,"target/stock-observe",observer);
  const {name,spec,build}=json(join(dir,"input.json"));
  const identity=goldbergSteamId(slotPaths(slot).dir);
  if (!identity || !/^\d{17}$/.test(identity) || basename(paths.profile)!==identity+".arkprofile")
    throw Error("Rig identity differs from starting profile");
  const save=readFileSync(paths.save),profile=readFileSync(paths.profile);
  const gameIni=paths.gameIni ? readFileSync(paths.gameIni):undefined;
  if ((gameIni && hash(gameIni))!==hashes.gameIni) throw Error("Changed starting Game.ini");
  if (hash(save)!==hashes.save || hash(profile)!==hashes.profile || spec.saveHash!==hashes.save ||
      basename(paths.save)!=="TheIsland.ark" || !observer.startsWith(name+"-") ||
      !spec.mods.every((m:string)=>/^[1-9]\d{0,18}$/.test(m)) || json(join(dir,"boot.json")).errors.length)
    throw Error("Unverified recording inputs");
  return {save,profile,gameIni,identity,hashes,build,mods:spec.mods as string[]};
}

export async function recordFixture(id:string,observer:string,slot:RigSlotName,secs:number,probeOnly=false,plan="") {
  const route=plan ? transferRoute(readFileSync(resolve(root,plan),"utf8")):undefined;
  const inputs=fixtureInputs(id,observer,slot,secs);
  const name="netrec-"+crypto.randomUUID().replaceAll("-","").slice(0,12);
  const run=(lease?:RigLease)=>recordClone(name,id,observer,slot,secs,inputs,route,lease);
  return probeOnly ? run() : withRecordingSlot(slot,name,run);
}

async function recordClone(name:string,id:string,observer:string,slot:RigSlotName,secs:number,
  {save,profile,gameIni,identity,hashes,build,mods}:ReturnType<typeof fixtureInputs>,route?:TransferRoute,lease?:RigLease) {
  const fixture={save:hashes.save,profile:hashes.profile,gameIni:hashes.gameIni??null};
  const dir=join(root,"target/net",name);
  mkdirSync(dir,{recursive:true});
  const dest="/srv/ark/server/ShooterGame/Saved/TestMap_"+name;
  const state="/srv/ark/testmaps/"+name+"/state";
  const mask=hex(0n);
  const testmap=(verb:string,...args:string[])=>{
    const call=Bun.spawnSync([process.execPath,"tools/openark.ts","vps","testmap",verb,name,"--owner","net-record",...args],
      {cwd:root,stdout:"pipe",stderr:"pipe",timeout:180000});
    if(call.exitCode!==0) throw Error("Recording testmap "+verb+" failed: "+call.stderr.toString().slice(-600));
  };
  const checked=async(cmd:string)=>{
    const r=await remote(cmd,false);
    if (r.status) throw Error("Stock recording command failed on "+name+" (exit "+r.status+")");
    return r.out;
  };
  console.log(name,"private recording",dir);
  await checked("umask 077; test ! -e /srv/ark/testmaps/"+name+" && mkdir "+dest);
  try {
    // Testmaps run with -ConfigsUseAltDir. Copy settings before boot,
    // otherwise the original reads defaults while replay uses custom rates.
    const inputs:[string,Buffer][]=[["TheIsland.ark",save],[identity+".arkprofile",profile]];
    if (gameIni) {
      await checked("umask 077; mkdir -p "+dest+"/Config/LinuxServer");
      inputs.push(["Config/LinuxServer/Game.ini",gameIni]);
    }
    for (const [file,bytes] of inputs) {
      const path=dest+"/"+file;
      const r=await sshRun("umask 077; cat > "+path+" && sha256sum "+path,{input:bytes,capture:true});
      if (r.status || String(r.stdout).trim().split(/\s/)[0]!==hash(bytes)) throw Error("Wrong starting fixture");
    }
    console.log(name,"verified starting save and profile, booting stock");
    testmap("up","--ttl","3600","--holder-pid",String(process.pid),"--map","TheIsland","--offpc-client",
      ...(mods.length?["--mods",mods.join(",")]:[]),"--arkfix-mask",mask,"--arkfix",build.arkfix,"--livemods",build.livemods);
    const ports=testmapAccess(await checked("ark testmap status "+name+" --json"));
    await checked(placeScript(name,NET_RECORD_REQ,String(ports.game)));
    await checked(testmapLineScript(name,RECORDING_LINE,900));
    await checked("ark wait "+name+" ready");
    const boot=bootVerdict(await checked(bootScript([name])),[{name,label:"stock",mask}],build.hashes);
    if (boot.errors.length) throw Error("Stock boot or library mismatch");
    writeFileSync(join(dir,"start.json"),JSON.stringify({id,observer,slot,mods,boot,...fixture}));
    await probeRecorder(name,ports.game);
    if (!lease) return 0;
    await restartRecorder(name,ports.game);
    let layout=false;
    let routeError:unknown;
    try {
      await session(lease,DEFAULT_VPS_IP+":"+ports.query,ports.password,secs,async()=>{
        await checked(placeScript(name,NET_LAYOUT_REQ,"layout"));
        await checked(testmapLineScript(name,NET_LAYOUT_DONE,120));
        layout=true;
      },identity,route);
    } catch (error) {
      if (!layout || !route) throw error;
      routeError=error;
    } finally {
      // Keep partial captures for diagnosis but never mark a failed join complete.
      await checked(placeScript(name,NET_RECORD_STOP,"stop"));
      await checked(testmapLineScript(name,NET_RECORD_DONE,120,2));
      const files=layout?[NET_RECORD_BIN,NET_LAYOUT_TXT]:[NET_RECORD_BIN];
      if ((await checked("if test -f "+state+"/net-frames.tsv; then echo yes; fi")).trim()==="yes")
        files.push("net-frames.tsv");
      for (const file of files) {
        const local=join(dir,file);
        await sshPullFile(state+"/"+file,local);
        const digest=hash(readFileSync(local));
        if (!(await checked("sha256sum "+state+"/"+file)).startsWith(digest+" ")) throw Error("Incomplete capture transfer");
        console.log(file,digest);
      }
    }
    const raw=join(dir,"stock.jsonl");
    const code=await convertRecording([join(dir,NET_RECORD_BIN),raw]);
    if (code) return code;
    const frames=Bun.file(join(dir,"net-frames.tsv"));
    if (await frames.exists()) {
      // Bind the timeline to exactly this converter output. The pin covers
      // both inputs, and the normal packet decoder only reads datagrams.
      const timeline=await frames.text();
      if (timeline.trim().split("\n").length<2) throw Error("Missing game-thread samples for joined client");
      appendFileSync(raw,JSON.stringify({kind:"stockFrames",source:hash(readFileSync(raw)),timeline,fixture,layout:hash(readFileSync(join(dir,NET_LAYOUT_TXT)))})+"\n");
    }
    if (routeError) throw routeError;
    return 0;
  } finally {
    if ((await checked("if test -d /srv/ark/testmaps/"+name+"; then echo yes; fi")).trim()==="yes")
      testmap("down","--purge");
    else await checked("set -e; cd "+dest+"; rm -f TheIsland.ark "+identity+".arkprofile Config/LinuxServer/Game.ini; "+
      "if test -d Config/LinuxServer; then rmdir Config/LinuxServer; fi; if test -d Config; then rmdir Config; fi; cd ..; rmdir "+dest);
    console.log(name,"testmap removed");
  }
}
