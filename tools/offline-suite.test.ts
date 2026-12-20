import {expect,test} from "bun:test";
import {mkdtempSync,writeFileSync,rmSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {checkRecordingFixture,compareAll,recordedPackets,recordedLayout} from "./offline-suite.ts";
import {recheckSuite} from "./offline-recheck.ts";

test("a recheck cannot accept a changed recording, a substituted response or missing checks",()=>{
  const dir=mkdtempSync(join(tmpdir(),"frozen-suite-"));
  const hash=(text:string)=>new Bun.CryptoHasher("sha256").update(text).digest("hex");
  try {
    const source=join(dir,"stock.decoded.jsonl"), file=join(dir,"suite.json"), report=join(dir,"inventory.json");
    const header={adapter:"a",capture:hash("source"),save:"s",profile:"p"};
    const inventory=JSON.stringify({...header,responseHash:hash("old")});
    writeFileSync(source,"source");
    writeFileSync(report,inventory);
    writeFileSync(file,JSON.stringify({...header,runs:[{name:"inventory",report,reportHash:hash(inventory),code:0},
      {name:"effects",error:"No supported item-use requests"}]}));
    writeFileSync(join(dir,"rust.txt"),"new");
    const recheck=recheckSuite(file);
    expect(recheck.code).toBe(2);
    expect(recheck.errors).toContain("Unexpected suite size");
    expect(recheck.errors.join(" ")).toContain("rust.txt");
    expect(recheck.errors.join(" ")).toContain("No supported item-use requests");
    writeFileSync(source,"another recording");
    expect(()=>recheckSuite(file)).toThrow("Missing or changed evidence");
  } finally {rmSync(dir,{recursive:true,force:true});}
});

test("only complete raw packets in both directions reach the current decoder", () => {
  const row = {kind:"datagram",t_ms:15,dir:"S2C",hex:"01",bytes:1};
  const text = [row,{kind:"rpc",name:"old"}, {...row,dir:"C2S"}].map(r => JSON.stringify(r)).join("\n");
  expect(recordedPackets(text)).toHaveLength(2);
  expect(() => recordedPackets(text.replace('"bytes":1','"bytes":2'))).toThrow();
  expect(() => recordedPackets(JSON.stringify(row))).toThrow();
  const prefix=text+"\n";
  const source=new Bun.CryptoHasher("sha256").update(prefix).digest("hex");
  const frames=JSON.stringify({kind:"stockFrames",source,timeline:"example"});
  const carried:string[]=[];
  expect(recordedPackets(prefix+frames+"\n",s=>carried.push(s))).toHaveLength(2);
  expect(carried).toEqual([frames]);
  expect(()=>recordedPackets(prefix.replace("01","02")+frames)).toThrow("Unbound");
  expect(()=>recordedPackets(prefix+frames+"\n"+frames)).toThrow("Unbound");
});

test("a recording with stock rates cannot acquire custom level multipliers on replay",()=>{
  const hashes={save:"a",profile:"b"};
  const raw=JSON.stringify({fixture:{...hashes,gameIni:null}});
  checkRecordingFixture(raw,hashes);
  for (const bad of [{gameIni:"tuned"},{save:"other"},{profile:"other"}])
    expect(()=>checkRecordingFixture(raw,{...hashes,...bad})).toThrow("mismatch");
  expect(()=>checkRecordingFixture(JSON.stringify({fixture:{...hashes,gameIni:"tuned"}}),hashes)).toThrow("mismatch");
});

test("bounded parallel comparisons finish independently and validate in declared order",async()=>{
  const dir=mkdtempSync(join(tmpdir(),"concurrent-checks-"));
  try {
    const started:string[]=[];
    let release!:()=>void;
    const pending=new Promise<void>(resolve=>{release=resolve;});
    const job=(name:string,adapter:string)=>async(publish:(file:string)=>void)=>{
      started.push(name);
      if (name==="first") await pending;
      if (name==="third") release();
      const file=join(dir,name+".json");
      writeFileSync(file,JSON.stringify({capture:"a",adapter}));
      publish(file);
      return 0;
    };
    const run=compareAll({first:job("first","b"),second:job("second","c"),third:job("third","b")},"a",2);
    expect(started).toEqual(["first","second"]);
    const result=await run;
    expect(result.runs.map(r=>[r.name,r.code])).toEqual([["first",0],["second",2],["third",0]]);
  } finally {rmSync(dir,{recursive:true,force:true});}
});

test("one blocked comparison keeps other results and mixed inputs cannot pass", async () => {
  const dir = mkdtempSync(join(tmpdir(),"offline-suite-"));
  try {
    let next=0;
    const run = (code:number,changes={}) => (publish:(path:string)=>void) => {
      const file=join(dir,"receipt"+next+++".json");
      writeFileSync(file,JSON.stringify({capture:"a",adapter:"b",save:"c",profile:"d",...changes}));
      publish(file);
      return code;
    };
    const result = await compareAll({inventory:run(1),movement:()=>{throw Error("missing")},effects:run(0)},"a");
    expect(result.code).toBe(2);
    expect(result.runs.map(r=>r.code)).toEqual([1,2,0]);
    for (const key of ["capture","adapter","save","profile","gameIni","actorDefaults"])
      expect((await compareAll({inventory:run(0),world:run(0,{[key]:"other"})},"a")).code).toBe(2);
    expect((await compareAll({inventory:run(0),restoredWeapons:run(0,{profile:"other"})},"a")).code).toBe(2);
    expect((await compareAll({inventory:run(0),world:run(1)},"a")).code).toBe(1);
    expect((await compareAll({inventory:run(0),world:run(0)},"a")).code).toBe(0);
  } finally { rmSync(dir,{recursive:true,force:true}); }
});

test("ignore unbound neighboring layouts and reject substituted recorded layouts",()=>{
  const dir=mkdtempSync(join(tmpdir(),"recorded-layout-"));
  try {
    const path=join(dir,"trace.jsonl"), table=join(dir,"net-layout.txt");
    const layout=new Bun.CryptoHasher("sha256").update("fixture").digest("hex");
    writeFileSync(table,"fixture");
    expect(recordedLayout(path,"{}")).toBeUndefined();
    expect(recordedLayout(path,JSON.stringify({layout}))?.toString()).toBe("fixture");
    writeFileSync(table,"other");
    expect(()=>recordedLayout(path,JSON.stringify({layout}))).toThrow("Changed recorded layout");
  } finally {rmSync(dir,{recursive:true,force:true});}
});
