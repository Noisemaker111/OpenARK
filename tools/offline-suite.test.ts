import {expect,test} from "bun:test";
import {mkdtempSync,writeFileSync,rmSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {compareAll,recordedPackets} from "./offline-suite.ts";

test("only complete raw packets in both directions reach the current decoder", () => {
  const row = {kind:"datagram",t_ms:15,dir:"S2C",hex:"01",bytes:1};
  const text = [row,{kind:"rpc",name:"old"}, {...row,dir:"C2S"}].map(r => JSON.stringify(r)).join("\n");
  expect(recordedPackets(text)).toHaveLength(2);
  expect(() => recordedPackets(text.replace('"bytes":1','"bytes":2'))).toThrow();
  expect(() => recordedPackets(JSON.stringify(row))).toThrow();
});

test("one blocked comparison keeps other results and mixed inputs cannot pass", () => {
  const dir = mkdtempSync(join(tmpdir(),"offline-suite-"));
  try {
    const file = join(dir,"receipt.json");
    const run = (code:number,changes={}) => (publish:(path:string)=>void) => {
      writeFileSync(file,JSON.stringify({capture:"a",adapter:"b",save:"c",profile:"d",...changes}));
      publish(file);
      return code;
    };
    const result = compareAll({inventory:run(1),movement:()=>{throw Error("missing")},effects:run(0)},"a");
    expect(result.code).toBe(2);
    expect(result.runs.map(r=>r.code)).toEqual([1,2,0]);
    for (const key of ["capture","adapter","save","profile"])
      expect(compareAll({inventory:run(0),world:run(0,{[key]:"other"})},"a").code).toBe(2);
    expect(compareAll({inventory:run(0),restoredWeapons:run(0,{profile:"other"})},"a").code).toBe(2);
    expect(compareAll({inventory:run(0),world:run(1)},"a").code).toBe(1);
    expect(compareAll({inventory:run(0),world:run(0)},"a").code).toBe(0);
  } finally { rmSync(dir,{recursive:true,force:true}); }
});
