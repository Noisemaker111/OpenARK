import { expect, test } from "bun:test";
import { compareEvidence, inspectTrace, main, prefix } from "./stock-compare.ts";

function session(weights: number[], action = "ServerRequestActorItems", guid = 1) {
  const events = [
    { kind: "spawn", class: "Survivor", guid },
    { kind: "subobject", actor_guid: guid, guid: guid + 1, name: "Inventory" },
    { kind: "rpc", dir: "C2S", name: action, args: { slot: 2 } },
    ...weights.map(weight => ({ kind: "props", guid: guid + 1, props: { weight } })),
  ];
  return events.map((e,i) => JSON.stringify({ dir: "S2C", t_ms: i, ...e })).join("\n");
}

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
