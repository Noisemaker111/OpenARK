// Preserve the exact starting world and survivor for a joined stock recording.
// The private recording and its boot evidence stay together under target/net.
import {mkdirSync,readFileSync,writeFileSync} from "node:fs";
import {basename,join,resolve} from "node:path";
import {sshRun,sshPullFile} from "../ark-render/tools/lib/ssh.ts";
import {DEFAULT_VPS_IP} from "../ark-render/tools/lib/env.ts";
import {testmapLineScript} from "../ark-render/tools/vps/testmap.ts";
import {type RigSlotName,slotPaths} from "./accept/lease.ts";
import {goldbergSteamId} from "./accept/identity.ts";
import {bootScript,bootVerdict} from "./parity/steps.ts";
import {hex} from "./parity/cases.ts";
import {NET_LAYOUT_DONE,NET_LAYOUT_REQ,NET_LAYOUT_TXT,NET_RECORD_BIN,NET_RECORD_DONE,
  NET_RECORD_REQ,NET_RECORD_STOP,RECORDING_LINE,placeScript,remote,session,testmapAccess,
  convertRecording,probeRecorder,restartRecorder} from "./net.ts";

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
  if (hash(save)!==hashes.save || hash(profile)!==hashes.profile || spec.saveHash!==hashes.save ||
      basename(paths.save)!=="TheIsland.ark" || !observer.startsWith(name+"-") ||
      !spec.mods.every((m:string)=>/^[1-9]\d{0,18}$/.test(m)) || json(join(dir,"boot.json")).errors.length)
    throw Error("Unverified recording inputs");
  return {save,profile,identity,hashes,build,mods:spec.mods as string[]};
}

export async function recordFixture(id:string,observer:string,slot:RigSlotName,secs:number,probeOnly=false) {
  const {save,profile,identity,hashes,build,mods}=fixtureInputs(id,observer,slot,secs);
  const name="netrec-"+crypto.randomUUID().replaceAll("-","").slice(0,12);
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
    for (const [file,bytes] of [["TheIsland.ark",save],[identity+".arkprofile",profile]] as const) {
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
    writeFileSync(join(dir,"start.json"),JSON.stringify({id,observer,slot,mods,boot,save:hashes.save,profile:hashes.profile}));
    await probeRecorder(name,ports.game);
    if (probeOnly) return 0;
    await restartRecorder(name,ports.game);
    let layout=false;
    try {
      await session(slot,name,DEFAULT_VPS_IP+":"+ports.query,ports.password,secs,async()=>{
        await checked(placeScript(name,NET_LAYOUT_REQ,"layout"));
        await checked(testmapLineScript(name,NET_LAYOUT_DONE,120));
        layout=true;
      },identity);
    } finally {
      // Keep partial captures for diagnosis but never mark a failed join complete.
      await checked(placeScript(name,NET_RECORD_STOP,"stop"));
      await checked(testmapLineScript(name,NET_RECORD_DONE,120,2));
      for (const file of layout?[NET_RECORD_BIN,NET_LAYOUT_TXT]:[NET_RECORD_BIN]) {
        const local=join(dir,file);
        await sshPullFile(state+"/"+file,local);
        const digest=hash(readFileSync(local));
        if (!(await checked("sha256sum "+state+"/"+file)).startsWith(digest+" ")) throw Error("Incomplete capture transfer");
        console.log(file,digest);
      }
    }
    return convertRecording([join(dir,NET_RECORD_BIN),join(dir,"stock.jsonl")]);
  } finally {
    if ((await checked("if test -d /srv/ark/testmaps/"+name+"; then echo yes; fi")).trim()==="yes")
      testmap("down","--purge");
    else await checked("rm -f "+dest+"/TheIsland.ark "+dest+"/"+identity+".arkprofile && rmdir "+dest);
    console.log(name,"testmap removed");
  }
}
