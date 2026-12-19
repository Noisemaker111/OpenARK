import { expect, test } from "bun:test";
import { alignmentEvidence, compareEvidence, inspectTrace, main, parseClockShifts, prefix, startingStateGap, repeatGaps, reviewEvidence, serverReceipt } from "./stock-compare.ts";

test("review preserves actor changes and duplicate occurrences even with equal totals", () => {
  const trace = inspectTrace(session([1]));
  const report = (...ids: string[]) => compareEvidence(trace,trace,ids.map(identity => ({
    dir:"S2C",kind:"missing_property",name:"Weight",identity,
  })));
  const result = reviewEvidence(report("a","a","c"),report("a","b","b"));
  expect(result.groups[0]).toMatchObject({count:3,added:2,removed:2,repeated:1,changed:0});
  const changed = report("a","a");
  Object.assign(changed.differences[0]!, {rust:"other value"});
  expect(reviewEvidence(changed,report("a","a")).groups[0]).toMatchObject({repeated:1,changed:1});
  expect(result.gaps).toContain("server receipt unverified");
  expect(reviewEvidence(report("a"),report("b"),"missing_property weight b").groups[0]).toMatchObject({count:0,removed:1});
  expect(reviewEvidence(report("a"),undefined,"absent").groups).toHaveLength(0);
});

function session(weights: number[], action = "ServerRequestActorItems", guid = 1) {
  const events = [
    { kind: "spawn", class: "Survivor", guid },
    { kind: "subobject", actor_guid: guid, guid: guid + 1, name: "Inventory" },
    { kind: "rpc", dir: "C2S", name: action, args: { slot: 2 } },
    ...weights.map(weight => ({ kind: "props", guid: guid + 1, props: { weight } })),
  ];
  return events.map((e,i) => JSON.stringify({ dir: "S2C", t_ms: i, ...e })).join("\n");
}

test("decoder gaps retain direction, repeated counts and one-based evidence lines", () => {
  const event = (dir: string) => JSON.stringify({ t_ms:0, kind:"raw_undecoded", dir, error:"missing layout" });
  const evidence = inspectTrace(["",event("S2C"),event("C2S"),event("S2C")].join("\n"));
  expect(evidence.coverage.decoderErrors).toEqual([
    {reason:"S2C missing layout",count:2,firstLine:2},
    {reason:"C2S missing layout",count:1,firstLine:3},
  ]);
  expect(evidence.coverage.undecodedInputs).toBe(1);
});

test("a shared position is ambiguous only for distinct actors of the same class", () => {
  const actor = (guid:number) => [
    {kind:"spawn",detail:"loc=[1,2,3]"},
    {kind:"props",props:{StructureID:guid}},
    {kind:"props",props:{StructureID:guid}},
  ].map(e=>JSON.stringify({...e,guid,class:"Bed",t_ms:0,dir:"S2C"})).join("\n");
  expect(inspectTrace(actor(2)).coverage.ambiguousSites).toHaveLength(0);
  expect(inspectTrace(actor(2)+"\n"+actor(3)).coverage.ambiguousSites).toEqual([{site:"Bed loc=[1,2,3]",actors:2}]);
});

test("same final weight cannot hide a transient inventory difference", () => {
  const a = inspectTrace(session([0, 15, 0]));
  const b = inspectTrace(session([0, 10, 0]));
  const report = compareEvidence(a,b,[]);
  expect(report.status).toBe("different");
  expect(report.transitions[0]).toMatchObject({field: "Survivor#0/Inventory.weight", index: 1, stock: {value:"15"}, rust: {value:"10"}});
  expect(compareEvidence(a,inspectTrace(session([0, 15, 15, 0], undefined, 9)),[]).status).toBe("observed-match");
});

test("missing world, unknown bytes and different requests cannot pass", () => {
  const a = inspectTrace(session([1]));
  for (const text of ["", session([1], "ServerMove"), session([1]) + '\n{"dir":"S2C","kind":"raw_undecoded","t_ms":5}']) {
    expect(compareEvidence(a,inspectTrace(text),[]).status).toBe("inconclusive");
  }
  expect(compareEvidence(a,a,[{dir:"S2C",kind:"missing_rpc",name:"ClientX",identity:"A"}]).status).toBe("different");
  expect(() => inspectTrace('{"dir":"C2S","kind":"datagram","hex":"ab1","t_ms":1}')).toThrow();
  expect(() => main(["--stock","a","--rust","b","--replay","localhost"])).toThrow();
});

test("prefix excludes the first unmatched request and all later effects", () => {
  const text = session([1, 2]);
  const trace = inspectTrace(text);
  expect(inspectTrace(prefix(text, trace, 0)).coverage.fields).toBe(0);
  expect(inspectTrace(prefix(text, trace, 1)).coverage.fields).toBe(2);
  const reply = (name: string) => JSON.stringify({dir:"S2C",kind:"rpc",name,t_ms:6});
  const order = (a:string,b:string) => inspectTrace([text,reply(a),reply(b)].join("\n"));
  const result = compareEvidence(order("HUD","View"), order("View","HUD"), []);
  expect(result.firstResponseMismatch).toEqual({index:0,stock:"HUD",rust:"View"});
  expect(result.status).toBe("different");
});
test("input comparison follows a persistent dino across connection IDs and checks inline paths", () => {
  const capture = (id: number, dino: number, path: string) => [
    {kind:"spawn", guid:id, class:"Rex"},
    {kind:"props", guid:id, class:"Rex", props:{DinoID1:17, DinoID2:dino}},
    {kind:"rpc", dir:"C2S", name:"Inspect", args:{actor:"guid:"+id,inventory:"guid:1"},
      detail:"inline:"+id.toString(16).padStart(2,"0")+"000000"+path},
  ].map(e=>JSON.stringify({dir:"S2C",t_ms:0,...e})).join("\n");
  const a = inspectTrace(capture(4,5,"abcdef"));
  expect(inspectTrace(capture(12,5,"abcdef")).inputs).toEqual(a.inputs);
  expect(inspectTrace(capture(12,6,"abcdef")).inputs).not.toEqual(a.inputs);
  expect(inspectTrace(capture(12,5,"abcdff")).inputs).not.toEqual(a.inputs);
});

test("a missing server request or multiple client streams prevent a complete receipt", () => {
  const trace = inspectTrace(session([1]).replace('"kind":"rpc"','"kind":"rpc","actor_guid":2,"guid":3'));
  const row = JSON.stringify({dir:"in",kind:"rpc",peer:"a",name:"Controller::ServerRequestActorItems",detail:"idx=5 actor=2 target=3 args=1"});
  for (const invalid of ["actor=7 target=3 args=1","actor=2 target=4 args=1","actor=2 target=3 args=0",""]) {
    expect(serverReceipt(row.replace("actor=2 target=3 args=1",invalid),trace)).toMatchObject({complete:false,matched:1,routed:0,firstRouteMismatch:0});
  }
  expect(serverReceipt(row, trace).complete).toBe(true);
  expect(serverReceipt("", trace).complete).toBe(false);
  expect(serverReceipt(row+"\n"+row.replace('"a"','"b"'), trace).complete).toBe(false);
});

test("structure link evidence distinguishes changed IDs from changed neighbors", () => {
  const trace = inspectTrace(session([1]));
  const id = (x:number) => "Wall#site("+x+",0,0)";
  const change = (name:string, site:number, stock:string, rust:string) => ({
    name, identity:id(site), stock, rust, dir:"S2C", kind:"divergent_property",
  });
  const rows = [change("StructureID",1,"100","7"),change("StructureID",2,"200","8"),
    change("LinkedStructuresID[0]",1,"200","8"),change("LinkedStructuresID[1]",1,"200","7"),
    change("LinkedStructuresID[2]",1,"300","9")];
  const report = compareEvidence(trace,trace,rows);
  expect(reviewEvidence(report).structureLinks).toMatchObject({sameNeighbor:1,differentNeighbor:1,unresolved:1});
  expect(report.differences).toHaveLength(5);
  rows.push(change("StructureID",3,"200","5"));
  expect(reviewEvidence(compareEvidence(trace,trace,rows)).structureLinks.unresolved).toBe(3);
});

test("stock repeat requires independent raw traffic bound to matching starting state", () => {
  const trace = (hex:string,t_ms:number) => inspectTrace(JSON.stringify({kind:"datagram",dir:"C2S",hex,t_ms})+"\n"+session([1]));
  const a=trace("01",0), b=trace("02",1);
  const x="a".repeat(64), y="b".repeat(64);
  const first={captureSha256:x,bundleSha256:x,saveSha256:x,configSha256:x,buildSha256:x,scenarioSha256:x};
  const second={...first,captureSha256:y};
  expect(repeatGaps(a,b,[first,second],[x,y])).toEqual([]);
  expect(startingStateGap(x,first,x)).toBeUndefined();
  expect(startingStateGap(y,first,x)).toContain("another capture");
  expect(startingStateGap(x,first,y)).toContain("different");
  expect(startingStateGap(x,{captureSha256:x},x)).toContain("unverified");
  expect(repeatGaps(a,b,[first,{...second,bundleSha256:y}],[x,y])).toContain("different starting save, profiles or tribes");
  expect(repeatGaps(a,trace("01",4),[first,second],[x,y])).toContain("same packet stream supplied twice");
  expect(repeatGaps(a,b,[first,{...second,saveSha256:y}],[x,y])).toContain("missing or different saveSha256");
  expect(repeatGaps(a,b,[first,second],[x,x])).toContain("capture hash does not match fixture");
  expect(repeatGaps(a,inspectTrace(session([1])))).toHaveLength(2);
});

test("startup counts only RPCs before the first opposing RPC", () => {
  const events=["S2C","S2C","C2S","S2C"].map((dir,i)=>JSON.stringify({t_ms:i,dir,kind:"rpc",name:"rpc"+i}));
  expect(inspectTrace(events.join("\n")).coverage.startup).toEqual({
    firstRequest:"rpc2",firstReply:"rpc0",requestsBeforeReply:0,repliesBeforeRequest:2,
  });
  expect(() => main(["--stock","a","--repeat","b","--clone","save"])).toThrow();
});

test("movement decisions and gaps stay separate from incoming RPC receipts", () => {
  const move = (sim_t:number) => JSON.stringify({sim_t, dir:"in",kind:"rpc",peer:"a",name:"Move::ServerMoveDual"});
  const log = [move(1), JSON.stringify({dir:"event",kind:"move_decision",name:"burst_spike"}), move(3.15)].join("\n");
  expect(serverReceipt(log,inspectTrace(session([1])))).toMatchObject({
    received:2, movement:{longestMoveGapMs:2150,decisions:{burst_spike:1}},
  });
});

test("coverage attributes missing fields only to matched unambiguous actors", () => {
  const actor = (guid:number,id:number,fields:object) => [
    {kind:"spawn",guid}, {kind:"props",guid,props:{DinoID1:id,DinoID2:2,...fields}},
  ].map(e=>JSON.stringify({t_ms:1,dir:"S2C",class:"Animal",...e})).join("\n");
  const stock=inspectTrace([actor(2,1,{Intent:1}),actor(4,2,{OnlyStock:1}),actor(6,3,{Ambiguous:1})].join("\n"));
  const rust=inspectTrace([actor(20,1,{}),actor(22,3,{}),actor(24,3,{})].join("\n"));
  const r=compareEvidence(stock,rust,[]).replication;
  expect(r).toMatchObject({matched:1,ambiguous:1,stockOnly:1,rustOnly:0});
  expect(r.fields).toEqual([{field:"Intent",expected:1,missing:1,classes:1,sample:"Animal#dino(1,2)"}]);
});

test("compare full level paths before visibility, retaining wrong and missing words", () => {
  const mesh = (guid:number,level:string,words:number[]) => [
    {kind:"subobject",detail:";object_path=/Game/Maps/"+level+"."+level+".PersistentLevel.Foliage.Mesh_1"},
    {kind:"props",props:Object.fromEntries(words.map((v,i)=>["InstancesVisibility["+i+"]",v]))},
  ].map(e=>JSON.stringify({t_ms:1,dir:"S2C",class:"Mesh",guid,...e})).join("\n");
  const stock=inspectTrace([mesh(3,"A",[1,2]),mesh(5,"B",[1]),mesh(7,"C",[3])].join("\n"));
  const rust=inspectTrace([mesh(13,"b",[1]),mesh(15,"a",[1]),mesh(17,"C",[])].join("\n"));
  const r=compareEvidence(stock,rust,[]).replication.staticObjects;
  expect(r).toMatchObject({paired:3,masksEqual:1,masksDifferent:1,masksMissing:1});
  expect(r.examples).toHaveLength(2);
});

test("replay shifts preserve request numbers and exclude pre-clock waits", () => {
  const log = "replay-ready Ack elapsed_us=400000\r\nreplay-clock request=26 name=Read shift_us=1483243\r\n";
  expect(parseClockShifts(log)).toEqual([{request:26,name:"Read",shiftUs:1483243}]);
  expect(()=>parseClockShifts("replay-clock broken")).toThrow("Malformed");
});

test("world clock observations retain zero, input position and missing evidence", () => {
  const sample = (NetworkTime:number) => JSON.stringify({dir:"S2C",kind:"props",class:"ShooterGameState",props:{NetworkTime}});
  const request = JSON.stringify({dir:"C2S",kind:"rpc",name:"Start",t_ms:3});
  const r = alignmentEvidence([request,sample(20),sample(30)].join("\n"),sample(0),0);
  expect(r.worldClock.stock?.inputs).toBe(1);
  expect(r.worldClock.rustMinusStockSeconds).toBe(-20);
  expect(alignmentEvidence(request,sample(1),0).worldClock.rustMinusStockSeconds).toBeNull();
});

test("a dropped repeated request cannot move a later timestamp into the common prefix", () => {
  const events = (times:number[])=>times.map(t_ms=>JSON.stringify({dir:"C2S",kind:"rpc",name:"Move",t_ms})).join("\n");
  const {clock} = alignmentEvidence(events([0,10,20,30]),events([0,10,30]),2);
  expect(clock.timing.pairCount).toBe(2);
  expect(clock.timing.durationDiffMs).toBe(0);
});
