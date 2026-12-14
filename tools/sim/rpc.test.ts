import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import net from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import {
  SimClient,
  SimRpcError,
  type SimTransport,
  formatRpcRequest,
  parseRpcResponse,
  testmapSocketPath,
} from "./rpc.ts";
import { resolveScenarioPath } from "./runner.ts";

function makeMemoryTransport(handler: (req: { id: number; method: string; params: Record<string, unknown> }) => unknown): SimTransport {
  const lineCbs: Array<(l: string) => void> = [];
  const closeCbs: Array<(e?: Error) => void> = [];
  return {
    sendLine(line: string) {
      const parsed = JSON.parse(line) as { id: number; method: string; params: Record<string, unknown> };
      const out = handler(parsed);
      queueMicrotask(() => {
        for (const cb of lineCbs) cb(JSON.stringify(out));
      });
    },
    onLine(cb) {
      lineCbs.push(cb);
    },
    onClose(cb) {
      closeCbs.push(cb);
    },
    close() {
      for (const cb of closeCbs) cb();
    },
  };
}

describe("sim rpc framing & client", () => {
  const dirs: string[] = [];

  afterEach(() => {
    for (const d of dirs.splice(0)) {
      try {
        rmSync(d, { recursive: true, force: true });
      } catch {}
    }
  });

  test("formats and parses JSON-RPC 2.0 envelopes", () => {
    const req = JSON.parse(formatRpcRequest(3, "get_prop", { target: "world", path: "TimeSeconds" }));
    expect(req).toEqual({
      jsonrpc: "2.0",
      id: 3,
      method: "get_prop",
      params: { target: "world", path: "TimeSeconds" },
    });

    const ok = parseRpcResponse<{ value: number }>('{"jsonrpc":"2.0","id":3,"result":{"value":12.5},"ms":0.4}');
    expect(ok.result?.value).toBe(12.5);
    expect(ok.ms).toBe(0.4);

    expect(() => parseRpcResponse("{broken")).toThrow(SimRpcError);
  });

  test("resolves testmap socket paths", () => {
    expect(testmapSocketPath("simrpc74")).toBe("/srv/ark/testmaps/simrpc74/state/sim.sock");
    expect(testmapSocketPath("/tmp/custom.sock")).toBe("/tmp/custom.sock");
  });

  test("propagates server error with method and failing step name", async () => {
    const transport = makeMemoryTransport((req) => ({
      jsonrpc: "2.0",
      id: req.id,
      error: {
        code: -32000,
        message: "set_prop: set_prop.write: property 'Bogus' not found",
        data: { method: "set_prop", step: "set_prop.write" },
      },
      ms: 0.2,
    }));
    const client = new SimClient(transport);
    try {
      await client.setProp("0x12340", "Bogus", 1);
      throw new Error("expected SimRpcError");
    } catch (e) {
      expect(e).toBeInstanceOf(SimRpcError);
      const err = e as SimRpcError;
      expect(err.method).toBe("set_prop");
      expect(err.step).toBe("set_prop.write");
      expect(err.message).toContain("set_prop.write");
    } finally {
      client.close();
    }
  });

  test("round-trips typed client calls over in-memory transport", async () => {
    const transport = makeMemoryTransport((req) => {
      if (req.method === "spawn") {
        return {
          jsonrpc: "2.0",
          id: req.id,
          result: { actor: "0x7f001000", ptr: "0x7f001000", name: "Rex_C_0", class: "Rex_Character_BP_C", location: [0, 0, 100], yaw: 0 },
          ms: 1.5,
        };
      }
      if (req.method === "step_ticks") {
        return {
          jsonrpc: "2.0",
          id: req.id,
          result: {
            ticks_elapsed: req.params.ticks ?? 1,
            start_tick: 10,
            end_tick: 10 + Number(req.params.ticks ?? 1),
            start_world_time_s: 50,
            end_world_time_s: 50.1,
            elapsed_world_s: 0.1,
            elapsed_wall_ms: 99,
          },
          ms: 99,
        };
      }
      return { jsonrpc: "2.0", id: req.id, result: { target: "world", path: "X", value: 7 }, ms: 0.1 };
    });
    const client = new SimClient(transport);
    try {
      const sp = await client.spawn("/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP.Rex_Character_BP_C");
      expect(sp.actor).toBe("0x7f001000");
      const st = await client.stepTicks({ ticks: 5 });
      expect(st.ticks_elapsed).toBe(5);
      const v = await client.getProp<number>("world", "X");
      expect(v).toBe(7);
    } finally {
      client.close();
    }
  });

  test("connects over a real local socket/pipe mock server", async () => {
    let sockPath: string;
    if (process.platform === "win32") {
      // Windows AF_UNIX sun_path is capped at 108 bytes (which long sandbox TEMP dirs exceed);
      // Node/Bun `net.createConnection` handles Win32 named pipes identically to Unix sockets.
      sockPath = `\\\\.\\pipe\\openark-simrpc-test-${process.pid}-${Date.now()}`;
    } else {
      const dir = mkdtempSync(path.join(tmpdir(), "osr-"));
      dirs.push(dir);
      sockPath = path.join(dir, "s.sock");
    }
    const server = net.createServer((conn) => {
      let buf = "";
      conn.on("data", (chunk) => {
        buf += chunk.toString("utf8");
        let nl = buf.indexOf("\n");
        while (nl >= 0) {
          const req = JSON.parse(buf.slice(0, nl));
          buf = buf.slice(nl + 1);
          conn.write(
            JSON.stringify({
              jsonrpc: "2.0",
              id: req.id,
              result: { echoMethod: req.method, params: req.params },
              ms: 0.05,
            }) + "\n",
          );
          nl = buf.indexOf("\n");
        }
      });
    });
    await new Promise<void>((res) => server.listen(sockPath, res));
    try {
      const client = await SimClient.connect({ socket: sockPath });
      try {
        const { result } = await client.call<{ echoMethod: string; params: { a: number } }>("ping", { a: 9 });
        expect(result.echoMethod).toBe("ping");
        expect(result.params.a).toBe(9);
      } finally {
        client.close();
      }
    } finally {
      await new Promise<void>((res) => server.close(() => res()));
    }
  });

  test("resolves built-in scenario names and errors cleanly on missing scripts", () => {
    expect(resolveScenarioPath("collision")).toMatch(/scenarios[\\/]collision\.ts$/);
    expect(resolveScenarioPath("ammo")).toMatch(/scenarios[\\/]ammo\.ts$/);
    expect(resolveScenarioPath("taming")).toMatch(/scenarios[\\/]taming\.ts$/);
    expect(() => resolveScenarioPath("definitely-does-not-exist-xyz")).toThrow(SimRpcError);
  });
});

type Req = { id: number; method: string; params: Record<string, unknown> };

/** A transport that answers through `reply` (null = no answer) and can be dropped like a dead ssh. */
function droppable(reply: (req: Req) => unknown | null) {
  const lineCbs: Array<(l: string) => void> = [];
  const closeCbs: Array<(e?: Error) => void> = [];
  const sent: Req[] = [];
  const t: SimTransport & { sent: Req[]; drop: (why: string) => void } = {
    sent,
    sendLine(line) {
      const req = JSON.parse(line) as Req;
      sent.push(req);
      const out = reply(req);
      if (out !== null) queueMicrotask(() => lineCbs.forEach((cb) => cb(JSON.stringify(out))));
    },
    onLine: (cb) => void lineCbs.push(cb),
    onClose: (cb) => void closeCbs.push(cb),
    close() {},
    drop: (why) => closeCbs.forEach((cb) => cb(new Error(why))),
  };
  return t;
}

const ok = (req: Req, result: unknown) => ({ jsonrpc: "2.0", id: req.id, result, ms: 0.1 });

describe("sim client survives a dropped ssh bridge", () => {
  test("a read in flight is sent again on the new bridge; a give_item in flight is not", async () => {
    // Dec 14: `exit code 255` mid smithy wait killed two 30-minute craft runs at their last step.
    const first = droppable(() => null);
    const second = droppable((req) =>
      req.method === "ping" ? ok(req, { pid: 7 }) : ok(req, { target: "0x1", values: { "InventoryItems.length": 261 } }),
    );
    const client = new SimClient(first, { reconnect: async () => second, delaysMs: [0] });
    client.serverPid = 7;
    const read = client.getProps("0x1", ["InventoryItems.length"]);
    const give = client.giveItem("0x1", "/Game/X.X_C", { quantity: 1 });
    await Promise.resolve();
    first.drop("exit code 255");
    await expect(give).rejects.toThrow(/may have run, so it was not sent again/);
    expect(await read).toEqual({ "InventoryItems.length": 261 });
    expect(client.reconnects).toBe(1);
    expect(second.sent.map((r) => r.method)).toEqual(["ping", "get_props"]);
    // Later calls go over the new bridge.
    expect((await client.getProps("0x1", ["InventoryItems.length"]))["InventoryItems.length"]).toBe(261);
    client.close();
  });

  test("a bridge that comes back to another server process (a handover) sends nothing again", async () => {
    const first = droppable(() => null);
    const second = droppable((req) => (req.method === "ping" ? ok(req, { pid: 99 }) : ok(req, { target: "0x1", path: "X", value: 1 })));
    const client = new SimClient(first, { reconnect: async () => second, delaysMs: [0] });
    client.serverPid = 7;
    const read = client.getProp("0x1", "X");
    await Promise.resolve();
    first.drop("exit code 255");
    await expect(read).rejects.toThrow(/pid 99, not 7/);
    expect(second.sent.map((r) => r.method)).toEqual(["ping"]);
    await expect(client.getProp("0x1", "X")).rejects.toThrow(/closed/);
  });

  test("gives up after its reconnect attempts and names the cause", async () => {
    const first = droppable(() => null);
    const client = new SimClient(first, {
      reconnect: async () => {
        throw new Error("sim.sock connect failed");
      },
      delaysMs: [0, 0],
    });
    const read = client.getProp("0x1", "X");
    await Promise.resolve();
    first.drop("exit code 255");
    await expect(read).rejects.toThrow(/2 reconnects failed \(last: sim.sock connect failed\)/);
  });

  test("a read whose array is longer than one reply carries throws instead of passing as the whole list", async () => {
    // Dec 14: a smithy with 261 items read as 64, and the finished pick at 261 looked missing.
    const t = droppable((req) =>
      ok(req, { target: "0x1", path: "InventoryItems", value: { $truncated: true, length: 70_000, items: [1, 2] } }),
    );
    const client = new SimClient(t);
    await expect(client.getProp("0x1", "InventoryItems")).rejects.toThrow(/has 70000 elements and one reply carries 2/);
    client.close();
  });
});
