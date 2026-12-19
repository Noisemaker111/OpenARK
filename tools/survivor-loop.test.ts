import {expect, test} from "bun:test";
import {mkdtempSync, mkdirSync, rmSync, writeFileSync} from "node:fs";
import {join} from "node:path";
import {tmpdir} from "node:os";
import {capturePlan, fingerprints, rustChecks} from "./survivor-loop.ts";

test("a release, stationary moves, and replies are not evidence of a shot or travel",()=>{
  const row = (name:string,more={})=>JSON.stringify({name,dir:"C2S",kind:"rpc",...more});
  const text = [row("ServerStopFire"),row("ServerStartFire",{dir:"S2C"}),row("ServerMoveDual"),
    row("ServerStartReload",{error:"unreadable"}),row("ServerTransferToRemoteInventory")].join("\n");
  const plan = capturePlan(text,{distinctReportedLocations:1,acceleratedSamples:0});
  expect(plan.unknown).toBe(1);
  for (const gap of ["fire","reload","travel","withdraw"]) expect(plan.missing).toContain(gap);
  expect(plan.missing).not.toContain("deposit");
  const action = capturePlan(row("ServerFireProjectile"),{distinctReportedLocations:2,acceleratedSamples:2});
  expect(action.missing).not.toContain("fire");
  expect(action.missing).not.toContain("travel");
  expect(action.unverified).toContain("original server restart");
});

test("empty test selections and ignored continuity checks cannot turn a loop green",()=>{
  expect(rustChecks("test result: ok. 0 passed",0).ok).toBe(false);
  expect(rustChecks("test continuity::cold_rejoin ... ignored",0).missing).toContain("restart");
  expect(rustChecks("test continuity::cold_rejoin ... ok\r\n",1).missing).not.toContain("restart");
  expect(rustChecks("test continuity::cold_rejoin ... ok\r\n",1).ok).toBe(false);
});

test("same-size edits to a pinned recording, save, profile, collision data or supplement are visible",()=>{
  const dir=mkdtempSync(join(tmpdir(),"survivor-loop-"));
  try {
    const p={raw:join(dir,"raw"),save:join(dir,"save"),profile:join(dir,"profile"),
      physics:join(dir,"physics"),content:dir,supplement:join(dir,"extra")};
    mkdirSync(join(p.supplement,"Dinos"),{recursive:true});
    const files=[p.raw,p.save,p.profile,p.physics,join(p.supplement,"Dinos","test.uasset")];
    for (const f of files) writeFileSync(f,"1");
    const before=fingerprints(p);
    for (const f of files) {
      writeFileSync(f,"2");
      expect(fingerprints(p)).not.toEqual(before);
      writeFileSync(f,"1");
    }
    expect(fingerprints(p)).toEqual(before);
  } finally {rmSync(dir,{recursive:true,force:true});}
});
