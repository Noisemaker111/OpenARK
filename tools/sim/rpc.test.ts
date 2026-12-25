import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync } from "node:fs";
import net from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { SimClient, SimRpcError, type SimTransport, formatRpcRequest, parseRpcResponse } from "./rpc.ts";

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

});
