import {expect,test} from "bun:test";
import {existsSync} from "node:fs";
import {join} from "node:path";
import {bunPassed,editLane,editQueue,focusArgs,rustChecks,scenarios} from "./rust-focus.ts";

test("scenario selection requires a real Rust binary and comparator suite",()=>{
  expect(focusArgs(["movement","--watch"]).watching).toBe(true);
  expect(focusArgs(["structures","--save","copy.ark","--watch"]).save).toBe("copy.ark");
  for (const args of [[],["other"],["toString"],["world","--typo"],["world","--watch","extra"],
      ["structures"],["structures","--save"],["world","--save","copy.ark"]])
    expect(()=>focusArgs(args)).toThrow("Usage");
  for (const {suite,target,tests} of Object.values(scenarios)) {
    expect(existsSync(join(import.meta.dir,suite+".test.ts"))).toBe(true);
    expect(existsSync(join(import.meta.dir,"../games/evolved/ark-server/tests",target+".rs"))).toBe(true);
    expect(Object.keys(tests).length).toBeGreaterThan(0);
  }
});

test("empty, ignored, partial or failed test runs stay red",()=>{
  const tests={first:"module::one",second:"two"};
  const text="test module::one ... ok\r\ntest two ... ok\n";
  expect(rustChecks(text,0,tests).ok).toBe(true);
  expect(rustChecks(text,1,tests).ok).toBe(false);
  expect(rustChecks(text.replace("two ... ok","two ... ignored"),0,tests).missing).toEqual(["second"]);
  expect(rustChecks("test result: ok. 0 passed",0,tests).ok).toBe(false);
  expect(bunPassed(" 2 pass\n 0 fail\n",0)).toBe(true);
  for (const output of [""," 0 pass"," 1 pass\n 1 skip","1 pass\n1 fail","1 pass\n1 todo"])
    expect(bunPassed(output,0)).toBe(false);
  expect(bunPassed("1 pass",1)).toBe(false);
});

test("tool changes avoid Cargo and generated outputs never trigger another run",()=>{
  expect(editLane("games\\evolved\\ark-server\\src\\physics_bridge.rs")).toBe("rust");
  expect(editLane("helpers/ark-contracts/Cargo.toml")).toBe("rust");
  expect(editLane("tools/offline-world.ts")).toBe("tools");
  expect(editLane("tsconfig.json")).toBe("tools");
  for (const p of ["target/a.rs","tools/node_modules/test.ts","games/evolved/ark-server/target/gen.rs","tools/tmp.jsonl"])
    expect(editLane(p)).toBeUndefined();
});

test("saves during a run coalesce, a stale pass cannot win and unrelated saves do not clear failures",async()=>{
  const calls:string[]=[],reports:boolean[]=[];
  let rustOK=true;
  const queue=editQueue(async lane=>{
    calls.push(lane);
    return lane==="tools" || rustOK;
  },ok=>reports.push(ok));
  const first=queue("rust","tools");
  rustOK=false;
  void queue("rust");
  void queue("rust");
  await first;
  expect(calls).toEqual(["rust","tools","rust"]);
  expect(reports).toEqual([false]);
  await queue("tools");
  expect(reports).toEqual([false,false]);
  rustOK=true;
  await queue("rust");
  expect(reports).toEqual([false,false,true]);
});
