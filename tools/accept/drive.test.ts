import { expect, test } from "bun:test";
import { createServer } from "node:net";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { drive, stepRequest } from "./drive.ts";

test("act steps become the requests the game reads", () => {
  expect(stepRequest("key:F")).toEqual({ op: "action", name: "key:F" });
  expect(stepRequest("deposit:item=Mejoberry,target=Dodo_Character_BP,qty=5")).toEqual({ op: "action", name: "deposit:item=Mejoberry,target=Dodo_Character_BP,qty=5" });
  expect(stepRequest("click:engrams")).toEqual({ op: "ui_click", target: "engrams" });
  expect(stepRequest("fill:search=a=b")).toEqual({ op: "ui_fill", field: "search", text: "a=b" });
  expect(stepRequest("close")).toEqual({ op: "ui_close" });
  expect(stepRequest("wait:remote_inventory")).toEqual({ op: "wait_for", what: "remote_inventory", timeout_ms: 30_000 });
  expect(stepRequest("look:90:-30")).toEqual({ op: "look", yaw: 90, pitch: -30 });
  expect(() => stepRequest("look:north")).toThrow("degrees");
});

test("drive sends steps in order over one connection and stops at the first failure", async () => {
  const seen: unknown[] = [];
  let connections = 0;
  const path = process.platform === "win32" ? `\\\\.\\pipe\\openark-drive-test-${process.pid}` : join(tmpdir(), `drive-test-${process.pid}.sock`);
  const server = createServer((s) => {
    connections++;
    let buf = "";
    s.on("data", (d) => {
      buf += String(d);
      for (let nl = buf.indexOf("\n"); nl >= 0; nl = buf.indexOf("\n")) {
        const req = JSON.parse(buf.slice(0, nl)) as { name?: string };
        buf = buf.slice(nl + 1);
        seen.push(req.name);
        s.write(`${JSON.stringify(req.name === "access-inventory" ? { ok: false, error: "nothing is under the crosshair" } : { ok: true, text: "done" })}\n`);
      }
    });
  });
  await new Promise<void>((r) => server.listen(path, r));
  try {
    const lines: string[] = [];
    const code = await drive(["act", "inventory", "access-inventory", "key:F"], 0, (l) => lines.push(l), path);
    expect(code).toBe(1);
    expect(seen).toEqual(["inventory", "access-inventory"]);
    expect(connections).toBe(1);
    expect(lines[1]).toContain("nothing is under the crosshair");
  } finally {
    server.close();
  }
});
