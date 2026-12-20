import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { testmapLineScript } from "../ark-render/tools/vps/testmap.ts";
import {recordingJoin,recordingLease,verifyProbe} from "./net.ts";
import {fixtureInputs} from "./net-fixture.ts";
import {openedStructure,requireStack,roundTrip,stackOwner,transferRoute,transferStack} from "./net-transfer.ts";
import { keptRecording, layoutOf, NET_LAYOUT_DONE, NET_LAYOUT_REQ, NET_LAYOUT_TXT, NET_RECORD_BIN, NET_RECORD_DONE, NET_RECORD_REQ, NET_RECORD_STOP, placeScript, RECORDING_LINE, testmapAccess } from "./net.ts";

const read = (p: string) => readFileSync(resolve(import.meta.dir, "..", p), "utf8");

describe("openark net", () => {
  test("remote inventory requests must identify one saved structure across channel changes",()=>{
    const key=(sid:number)=>String(sid).padStart(32,"0")+"-61620030";
    const row=(sid:number,guid:number)=>JSON.stringify({dir:"event",kind:"remote_inventory",detail:"structure="+key(sid)+" inventory="+guid});
    const access=JSON.stringify({dir:"in",kind:"rpc",name:"ShooterPlayerController::ServerMultiUse"});
    const opened=(rows:string)=>openedStructure([row(3,4),access,rows].join("\n"),"ab");
    expect(opened(row(42,11)+"\n"+row(42,20))).toBe(key(42));
    expect(()=>opened(row(42,11)+"\n"+row(43,11))).toThrow("ambiguous");
    expect(()=>opened(row(0,11))).toThrow("Invalid");
    expect(()=>opened("")).toThrow("Missing");
    expect(()=>openedStructure(access+"\n"+row(42,11),"other")).toThrow("Invalid");
  });
  test("a restart must return the same stack once in the intended inventory",()=>{
    const header="remote: Box_C actor=Box_C_3 comp=Inventory\n";
    const row="remote id=5:2 qty=3 name=stone class=Stone_C";
    const parse=(list:string)=>stackOwner(header+list,"Box_C","5:2");
    const before=parse(row);
    expect(()=>requireStack(parse(row),before,"on rejoin")).not.toThrow();
    for (const bad of [{actor:"Box_C_4"},{owner:"own"},{quantity:2}])
      expect(()=>requireStack({...before,...bad},before,"on rejoin")).toThrow("on rejoin");
    expect(()=>parse(row+"\n"+row.replace("remote","own"))).toThrow("ambiguous");
    expect(()=>parse(row.replace("5:2","5:3"))).toThrow("Missing");
    const plan=transferRoute(JSON.stringify({actor:"Box_C",item:"5:2",stop:[0,0],aim:[0,0,0],speed:100,eyeHeight:50}));
    expect(()=>transferStack(plan,()=>header+row,before,"withdraw")).toThrow("after withdraw");
    expect(()=>transferStack(plan,()=>{throw Error("unexpected action")},before,"deposit")).toThrow("before deposit");
  });
  test("a full stack must change owners on the same container before it can come back",()=>{
    const route={actor:"Box_C",item:"5:2",stop:[200,0],aim:[300,0,50],speed:200,eyeHeight:60};
    const plan=transferRoute(JSON.stringify(route));
    const actions:string[]=[];
    const waits:string[]=[];
    const play=(middle:string)=>{
      let x=0;
      const views=["own",middle,"own"];
      roundTrip(plan,(verb,name)=>{
        if (verb==="state") return JSON.stringify({location:[x,0,0]});
        if (verb==="move") x=200;
        if (name==="transfer:list") return "remote: Box_C actor=Box_C_3 comp=Inventory\n  "+views.shift()+" id=5:2 qty=3 name=stone class=Stone_C";
        if (verb==="action") actions.push(name);
        if (verb==="wait") waits.push(name);
        return "";
      });
    };
    play("remote");
    expect(waits).toEqual(["screen:inventory","stack:remote:id=5:2,target=Box_C_3,qty=3","stack:own:id=5:2,target=Box_C_3,qty=3"]);
    expect(actions).toEqual(["access-inventory","deposit:id=5:2,target=Box_C_3,qty=3","withdraw:id=5:2,target=Box_C_3,qty=3"]);
    actions.length=0;
    expect(()=>play("own")).toThrow("after deposit");
    expect(actions.some(a=>a.startsWith("withdraw"))).toBe(false);
    expect(()=>transferRoute(JSON.stringify({...route,item:"5:2,target=bad"}))).toThrow();
  });
  test("only request the shot on the planned weapon and recheck before reloading",()=>{
    const plan=transferRoute(JSON.stringify({actor:"Box_C",item:"5:2",stop:[0,0],aim:[0,0,0],
      speed:200,eyeHeight:60,shootBeforeTravel:"WeapTest_C"}));
    const run=(weapons:string[])=>{
      const actions:string[]=[];
      expect(()=>roundTrip(plan,(cmd,name)=>{
        if (cmd==="state") return JSON.stringify({state:{phase:"in_world",equipped_weapon:weapons.shift()}});
        if (cmd==="action") actions.push(name);
        return "";
      })).toThrow("Unexpected starting weapon");
      return actions;
    };
    expect(run(["Wrong_C"])).toEqual([]);
    expect(run(["WeapTest_C","Wrong_C"])).toEqual(["fire"]);
    expect(run(["WeapTest_C","WeapTest_C","Wrong_C"])).toEqual(["fire","reload"]);
    expect(()=>transferRoute(JSON.stringify({...plan,shootBeforeTravel:12}))).toThrow();
  });
  test("preflight must observe the actual exchange in order on a single peer",()=>{
    const incoming={dir:"C2S",peer:"127.0.0.1:4567",hex:"2010"};
    const outgoing={dir:"S2C",peer:incoming.peer,hex:"210d"};
    const verify=(...rows:typeof incoming[])=>verifyProbe(rows.map(r=>JSON.stringify(r)).join("\n"),"2010","210d");
    verify(incoming,outgoing);
    expect(()=>verify(incoming)).toThrow();
    expect(()=>verify(outgoing,incoming)).toThrow();
    expect(()=>verify(incoming,{...outgoing,peer:"127.0.0.1:4568"})).toThrow();
    expect(()=>verify(incoming,{...outgoing,hex:"210e"})).toThrow();
    expect(()=>verify(incoming,outgoing,outgoing)).toThrow();
  });
  test("recording follows the actual join through mod load and keeps the password on stdin",()=>{
    expect(recordingLease("rig-1")).toEqual({slot:"rig-1",only:true,wait:true});
    expect(recordingJoin("host:123")).toEqual(["join","host:123","--password-stdin","--wait","--timeout","900"]);
    for(const [id,observer] of [["../case","obs-123456789abc-valid"],["ok","../path"],["ok",""]])
      expect(()=>fixtureInputs(id,observer,"rig-1",45)).toThrow(/Expected a pinned case/);
    expect(()=>fixtureInputs("ok","obs-123456789abc-valid","rig-1",NaN)).toThrow(/seconds/);
  });
  test("file names and log lines are arkfix's own", () => {
    const contract = read("helpers/ark-contracts/src/net_record.rs");
    for (const [name, value] of [["NET_RECORD_REQ", NET_RECORD_REQ], ["NET_RECORD_STOP", NET_RECORD_STOP], ["NET_RECORD_BIN", NET_RECORD_BIN], ["NET_RECORD_DONE", NET_RECORD_DONE]]) {
      expect(contract).toContain(`pub const ${name}: &str = "${value}";`);
    }
    const layout = read("helpers/ark-contracts/src/net_layout.rs");
    for (const [name, value] of [["NET_LAYOUT_REQ", NET_LAYOUT_REQ], ["NET_LAYOUT_TXT", NET_LAYOUT_TXT], ["NET_LAYOUT_DONE", NET_LAYOUT_DONE]]) {
      expect(layout).toContain(`pub const ${name}: &str = "${value}";`);
    }
    const netrec = read("ark-render/crates/arkfix/src/netrec.rs");
    expect(netrec).toContain(`"${RECORDING_LINE}{port}`);
    expect(netrec).toContain(`take(&dir, NET_LAYOUT_REQ)`);
    expect(netrec).toContain(`"{NET_LAYOUT_DONE}{} NetGUIDs`);
  });

  test("arkfix records from the game-mode tick and gives the GOT back first on deactivation", () => {
    const lib = read("ark-render/crates/arkfix/src/lib.rs");
    expect(lib).toMatch(/class_defaults::on_tick\(\);\s*netrec::on_tick\(\);/);
    expect(lib).toMatch(/arkfix_deactivate_v1\(\) \{\s*\/\/[^\n]*\n\s*netrec::deactivate\(\);\s*netfast::deactivate\(\);/);
  });

  test("requests land whole, ports come from status without the password, recordings stay on the box", () => {
    expect(placeScript("netrec-x", NET_RECORD_REQ, "7777")).toBe(
      "printf '%s\\n' '7777' > /srv/ark/testmaps/netrec-x/state/.net-record.req && mv /srv/ark/testmaps/netrec-x/state/.net-record.req /srv/ark/testmaps/netrec-x/state/net-record.req",
    );
    expect(testmapAccess('note\n{"game_port": 7841, "query_port": 27052, "admin_password": "x", "server_password": "pw"}')).toEqual({ game: 7841, query: 27052, password: "pw" });
    expect(() => testmapAccess("{}")).toThrow(/no ports/);
    expect(keptRecording("TheIsland", "20261214T1900")).toMatch(/^\/srv\/ark\/.+-net\/net-TheIsland-20261214T1900\.bin$/);
    expect(layoutOf("/srv/ark/x-net/net-TheIsland-1.bin")).toBe("/srv/ark/x-net/net-TheIsland-1.layout.txt");
    const w = testmapLineScript("netrec-x", RECORDING_LINE, 30);
    expect(w).toContain("timeout 30 journalctl --user -u ark-test-netrec-x.service -o cat -n all -f");
    expect(w).toContain(`grep -m1 -F -- '${RECORDING_LINE}'`);
    const second = testmapLineScript("netrec-x", RECORDING_LINE, 30, 2);
    expect(second).toContain("grep -m2 -F");
    // grep also succeeds on a single match when journalctl times out.
    expect(second).toContain('wc -l)" = 2 ]');
    expect(() => testmapLineScript("netrec-x", RECORDING_LINE, 30, 0)).toThrow();
  });
});
