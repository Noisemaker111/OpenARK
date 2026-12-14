import { describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { koRequest } from "./ko.ts";
import { lookAt, parseCount, parseVec3, standPoint, STAND_HEIGHT_CM, USE_REACH_CM } from "./player.ts";
import { SimRpcError } from "./rpc.ts";
import {
  MAX_STEP_TIMEOUT_S,
  clampStepTimeout,
  cmdSimRun,
  defineScenario,
  evalBody,
  makeStepper,
  runSteps,
  type SimScenarioContext,
  type SimScenarioStepLog,
  stepResultJson,
  withStepTimeout,
} from "./runner.ts";

function fakeCtx(): { ctx: SimScenarioContext; streamed: SimScenarioStepLog[] } {
  const streamed: SimScenarioStepLog[] = [];
  const { steps, step } = makeStepper((l) => streamed.push({ ...l }));
  const ctx = { client: null as never, testmap: "t", socketPath: "", contentDir: null, args: [], steps, step, cleanup() {}, reopen: async () => null as never };
  return { ctx, streamed };
}

describe("sim run steps", () => {
  test("each step's result streams as it ends, nested steps named parent/child", async () => {
    // Dec 14: results came only at the end, so a run dropped at its last step lost all of them.
    const { ctx, streamed } = fakeCtx();
    await ctx.step("outer", async () => {
      await ctx.step("inner", async () => ({ items: 261 }));
      expect(streamed.map((s) => s.step)).toEqual(["outer/inner"]);
      return 1;
    });
    expect(streamed.map((s) => [s.step, s.ok, s.result])).toEqual([
      ["outer/inner", true, { items: 261 }],
      ["outer", true, 1],
    ]);
  });

  test("a failing nested step names its full path once", async () => {
    const { ctx, streamed } = fakeCtx();
    const err = await ctx
      .step("add", () => ctx.step("wait", async () => Promise.reject(new SimRpcError("get_props", "transport_closed", "exit 255"))))
      .catch((e) => e as SimRpcError);
    expect(err.step).toBe("add/wait -> transport_closed");
    expect(streamed.map((s) => [s.step, s.ok])).toEqual([
      ["add/wait", false],
      ["add", false],
    ]);
  });

  test("a stuck step fails naming itself, and no step may wait past the 600 s tool wall", async () => {
    const never = new Promise<never>(() => {});
    await expect(withStepTimeout("add/hands_over_by_itself", never, 0.05)).rejects.toThrow(/step 'add\/hands_over_by_itself' still running after 0.05 s/);
    expect(clampStepTimeout(undefined)).toBe(300);
    expect(clampStepTimeout(900)).toBe(MAX_STEP_TIMEOUT_S);
    expect(MAX_STEP_TIMEOUT_S).toBeLessThan(600);
  });

  test("--only runs setup and the chosen step; a failed step does not stop the next", async () => {
    const ran: string[] = [];
    const sc = defineScenario({
      name: "demo",
      setup: async () => {
        ran.push("setup");
        return { n: 2 };
      },
      steps: [
        { name: "a", run: async (_c, s) => (ran.push("a"), { pass: s.n === 2 }) },
        { name: "b", run: async () => (ran.push("b"), Promise.reject(new Error("boom"))) },
        { name: "c", run: async () => (ran.push("c"), { pass: true, metrics: { x: 1 } }) },
        { name: "after_restart", manual: true, run: async () => (ran.push("after_restart"), { pass: true }) },
      ],
    });
    const all = await runSteps(sc, fakeCtx().ctx, null);
    expect(ran).toEqual(["setup", "a", "b", "c"]);
    expect(all.pass).toBe(false);
    expect(all.metrics.c).toEqual({ pass: true, x: 1 });
    ran.length = 0;
    const one = await runSteps(sc, fakeCtx().ctx, ["c"]);
    expect(ran).toEqual(["setup", "c"]);
    expect(one.pass).toBe(true);
    await expect(runSteps(sc, fakeCtx().ctx, ["nope"])).rejects.toThrow(/no step 'nope' in demo; its steps: a, b, c, after_restart/);
    ran.length = 0;
    await runSteps(sc, fakeCtx().ctx, ["after_restart"]);
    expect(ran).toEqual(["setup", "after_restart"]);
  });

  test("step results are kept whole up to 16 KB and cut to a summary past it", () => {
    expect(stepResultJson({ a: 1 })).toEqual({ a: 1 });
    expect(String(stepResultJson("x".repeat(20_000)))).toMatch(/\(20002 bytes\)$/);
    expect(stepResultJson(undefined)).toBeUndefined();
  });

  test("sim eval returns a bare expression and runs statements as written", () => {
    expect(evalBody("await c.ping()")).toBe("return (await c.ping());");
    expect(evalBody("const p = await c.ping(); return p.pid")).toBe("const p = await c.ping(); return p.pid");
  });
});

describe("stand-in player geometry", () => {
  test("stands in reach in front of the target at standing height and looks at it", () => {
    const target: [number, number, number] = [1000, 0, 100];
    const from = standPoint(target, [0, 0, 100]);
    expect(from).toEqual([1000 - USE_REACH_CM, 0, 100 + STAND_HEIGHT_CM]);
    const { yaw, pitch } = lookAt(from, target);
    expect(yaw).toBe(0);
    expect(pitch).toBeLessThan(0);
    expect(lookAt([0, 0, 0], [0, 100, 0]).yaw).toBe(90);
    expect(standPoint(target, target)).toEqual([1000 - USE_REACH_CM, 0, 100 + STAND_HEIGHT_CM]);
  });

  test("parses locations and counts", () => {
    expect(parseVec3("1,-2,3.5")).toEqual([1, -2, 3.5]);
    expect(parseVec3("[1, 2, 3]")).toEqual([1, 2, 3]);
    expect(() => parseVec3("1,2")).toThrow();
    expect(parseCount("x5")).toBe(5);
    expect(parseCount(undefined)).toBe(1);
    expect(() => parseCount("x0")).toThrow();
  });
});

describe("sim ko", () => {
  test("a spawned specimen is fresh unless --reuse, so a rerun never measures the last run's knocked-out dino", () => {
    const fresh = koRequest({ species: "Therizino", spawn: "/Game/PrimalEarth/Dinos/Therizinosaurus/Therizino_Character_BP.Therizino_Character_BP_C", at: "1,2,3" });
    expect(fresh).toContain("fresh=1");
    expect(fresh).toContain("at=1 2 3");
    expect(koRequest({ species: "Therizino", spawn: "/Game/X", reuse: true })).not.toContain("fresh=1");
    expect(koRequest({ species: "Rex" })).toBe("species=Rex\nsecs=60\nnetrate=0\nko=1\n");
  });
});

describe("sim run end to end on a mock sim.sock", () => {
  test("--only reruns one step and --out holds clean JSON while logs go to stderr", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "simrun-"));
    const sock = process.platform === "win32" ? `\\\\.\\pipe\\openark-simrun-${process.pid}-${Date.now()}` : path.join(dir, "s.sock");
    const server = net.createServer((conn) => {
      let buf = "";
      conn.on("data", (chunk) => {
        buf += chunk.toString("utf8");
        for (let nl = buf.indexOf("\n"); nl >= 0; nl = buf.indexOf("\n")) {
          const req = JSON.parse(buf.slice(0, nl));
          buf = buf.slice(nl + 1);
          const result = req.method === "ping" ? { pid: 42 } : { target: "0x1", path: "N", value: 261 };
          conn.write(`${JSON.stringify({ jsonrpc: "2.0", id: req.id, result, ms: 0.1 })}\n`);
        }
      });
    });
    await new Promise<void>((r) => server.listen(sock, r));
    const script = path.join(dir, "demo.ts");
    writeFileSync(
      script,
      `export const scenario = {
  name: "demo",
  setup: async (ctx) => ({ n: await ctx.client.getProp("0x1", "N") }),
  steps: [
    { name: "first", run: async () => { throw new Error("must not run"); } },
    { name: "second", run: async (ctx, s) => ({ pass: s.n === 261, metrics: { n: s.n } }) },
  ],
};
`,
    );
    const out = path.join(dir, "out.json");
    const logs: string[] = [];
    const write = process.stderr.write.bind(process.stderr);
    const log = console.log;
    process.stderr.write = ((s: string) => (logs.push(String(s)), true)) as typeof process.stderr.write;
    console.log = () => {};
    try {
      const code = await cmdSimRun([script, "--socket", sock, "--only", "second", "--out", out]);
      expect(code).toBe(0);
    } finally {
      process.stderr.write = write;
      console.log = log;
      await new Promise<void>((r) => server.close(() => r()));
    }
    const json = JSON.parse(readFileSync(out, "utf8"));
    expect(json.pass).toBe(true);
    expect(json.only).toEqual(["second"]);
    expect(json.steps.map((s: SimScenarioStepLog) => s.step)).toEqual(["setup", "second"]);
    expect(json.metrics.second).toEqual({ pass: true, n: 261 });
    expect(logs.some((l) => l.startsWith("[sim step] setup ok"))).toBe(true);
    rmSync(dir, { recursive: true, force: true });
  });
});
