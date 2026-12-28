import { describe, expect, test } from "bun:test";
import { type Client, type Table, handleMcp, helpText, matchWords, parseArgs, readToken, runCli } from "./server-mcp.ts";

// A slice of `GET /api/v1` as the panel generates it (ark-render/crates/panel/src/api).
const TABLE: Table = {
  version: 1,
  commands: [
    { name: "status", path: "/api/v1/status", mcp: "status", summary: "the cluster", usage: "ark status", job: false, remote: true, args: [], inputSchema: { type: "object", properties: {} } },
    {
      name: "start", path: "/api/v1/start", mcp: "start", summary: "start a map", usage: "ark start <map...>", job: true, remote: true,
      args: [{ name: "map", key: "map", kind: "words", help: "map" }], inputSchema: { type: "object" },
    },
    {
      name: "settings set", path: "/api/v1/settings/set", mcp: "settings_set", summary: "set one setting", usage: "ark settings set <name> <value> [--map <map>] [--dry-run]", job: false, remote: true,
      args: [
        { name: "name", key: "name", kind: "positional", help: "" },
        { name: "value", key: "value", kind: "positional", help: "" },
        { name: "map", key: "map", kind: "text", help: "" },
        { name: "dry-run", key: "dry_run", kind: "flag", help: "" },
      ],
      inputSchema: { type: "object" },
    },
    {
      name: "stage", path: "/api/v1/stage", mcp: "stage", summary: "stage", usage: "ark stage <kind> [args...]", job: false, remote: true,
      args: [{ name: "kind", key: "kind", kind: "positional", help: "" }, { name: "args", key: "args", kind: "rest", help: "" }], inputSchema: { type: "object" },
    },
    { name: "testmap hold", path: "/api/v1/testmap/hold", mcp: "testmap_hold", summary: "hold", usage: "ark testmap hold <name>", job: false, remote: false, args: [], inputSchema: { type: "object" } },
  ],
};

function fakeClient(answers: (path: string, body: any) => unknown) {
  const calls: { path: string; body: any; text: boolean }[] = [];
  const client: Client = {
    table: async () => TABLE,
    call: async (path, body, text = false) => {
      calls.push({ path, body, text });
      return answers(path, body);
    },
  };
  return { client, calls };
}

describe("openark server", () => {
  test("parses args the way the panel's table does", () => {
    const m = matchWords(TABLE, ["settings", "set", "TamingSpeedMultiplier", "3", "--map", "island", "--dry-run"])!;
    expect(m.cmd.name).toBe("settings set");
    expect(parseArgs(m.cmd.args, ["TamingSpeedMultiplier", "3", "--map", "island", "--dry-run"])).toEqual({ name: "TamingSpeedMultiplier", value: "3", map: "island", dry_run: true });
    expect(parseArgs(TABLE.commands[1].args, ["The", "Island"])).toEqual({ map: "The Island" });
    expect(parseArgs(TABLE.commands[3].args, ["mod", "731604991", "--map", "TheIsland"])).toEqual({ kind: "mod", args: ["731604991", "--map", "TheIsland"] });
    expect(() => parseArgs(m.cmd.args, ["X"])).toThrow("Missing <value>");
    expect(() => parseArgs(m.cmd.args, ["X", "1", "--nope"])).toThrow("Unknown argument");
  });

  test("settings set --dry-run posts typed args and prints the panel's text", async () => {
    const { client, calls } = fakeClient(() => "Dry run, nothing saved.");
    const out = await runCli(client, ["settings", "set", "TamingSpeedMultiplier", "3", "--map", "island", "--dry-run"]);
    expect(out).toBe("Dry run, nothing saved.");
    expect(calls).toEqual([{ path: "/api/v1/settings/set", body: { name: "TamingSpeedMultiplier", value: "3", map: "island", dry_run: true }, text: true }]);
  });

  test("job commands are followed with job wait", async () => {
    let waits = 0;
    const { client, calls } = fakeClient((path) => {
      if (path === "/api/v1/start") return { ok: true, job: 9 };
      waits++;
      return waits === 1 ? { running: true, log: ["starting"], shown: 1, name: "start The Island", ok: null } : { running: false, ok: true, log: ["online"], shown: 2, name: "start The Island" };
    });
    expect(await runCli(client, ["start", "island"])).toBe("start The Island: done");
    expect(calls.map((c) => c.path)).toEqual(["/api/v1/start", "/api/v1/job/wait", "/api/v1/job/wait"]);
    expect(calls[2].body).toEqual({ id: "9", since: 1, timeout_s: 25 });
  });

  test("MCP tools come from the table; terminal-only ones are hidden", async () => {
    const { client } = fakeClient(() => ({ ok: true, note: "Dry run" }));
    const list = (await handleMcp(client, { jsonrpc: "2.0", id: 1, method: "tools/list" })) as any;
    expect(list.result.tools.map((t: any) => t.name)).toEqual(["status", "start", "settings_set", "stage"]);
    const call = (await handleMcp(client, { jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "settings_set", arguments: { name: "X", value: "1", dry_run: true } } })) as any;
    expect(call.result.isError).toBe(false);
    expect(call.result.structuredContent).toEqual({ ok: true, note: "Dry run" });
    const hidden = (await handleMcp(client, { jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "testmap_hold" } })) as any;
    expect(hidden.error.code).toBe(-32602);
    expect(await handleMcp(client, { jsonrpc: "2.0", method: "notifications/initialized" })).toBeNull();
  });

  test("help and token", () => {
    expect(helpText(TABLE)).toContain("openark server settings set <name> <value> [--map <map>] [--dry-run]");
    expect(readToken({ OPENARK_SERVER_TOKEN: " abc " }, "/nonexistent/openark-token")).toBe("abc");
    expect(() => readToken({}, "/nonexistent/openark-token")).toThrow("token-sync");
  });
});
