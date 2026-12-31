import { describe, expect, test } from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  type Client,
  DEFAULT_URL,
  type ServerTarget,
  type Table,
  handleMcp,
  helpText,
  isReadOnlyCommand,
  loadTargets,
  matchWords,
  parseArgs,
  parseTargetFlags,
  readToken,
  resolveTarget,
  runCli,
  usageText,
} from "./server-mcp.ts";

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
    { name: "settings get", path: "/api/v1/settings/get", mcp: "settings_get", summary: "get settings", usage: "ark settings get [name]", job: false, remote: true, args: [{ name: "name", key: "name", kind: "optional", help: "" }], inputSchema: { type: "object" } },
    { name: "restart", path: "/api/v1/restart", mcp: "restart", summary: "restart a map", usage: "ark restart <map...>", job: true, remote: true, args: [{ name: "map", key: "map", kind: "words", help: "" }], inputSchema: { type: "object" } },
    { name: "testmap hold", path: "/api/v1/testmap/hold", mcp: "testmap_hold", summary: "hold", usage: "ark testmap hold <name>", job: false, remote: false, args: [], inputSchema: { type: "object" } },
  ],
};

function fakeClient(answers: (path: string, body: any) => unknown, target?: ServerTarget) {
  const calls: { path: string; body: any; text: boolean }[] = [];
  const client: Client = {
    ...(target ? { target } : {}),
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
    expect(list.result.tools.map((t: any) => t.name)).toEqual(["status", "start", "settings_set", "stage", "settings_get", "restart"]);
    const call = (await handleMcp(client, { jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "settings_set", arguments: { name: "X", value: "1", dry_run: true } } })) as any;
    expect(call.result.isError).toBe(false);
    expect(call.result.structuredContent).toEqual({ ok: true, note: "Dry run" });
    const hidden = (await handleMcp(client, { jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "testmap_hold" } })) as any;
    expect(hidden.error.code).toBe(-32602);
    expect(await handleMcp(client, { jsonrpc: "2.0", method: "notifications/initialized" })).toBeNull();
  });

  test("help and token", () => {
    expect(helpText(TABLE)).toContain("openark server settings set <name> <value> [--map <map>] [--dry-run]");
    expect(helpText(TABLE)).toContain("--target <name>");
    expect(usageText()).toContain("Usage: openark server [--prod|--target <name>] <command> [args...]");
    expect(readToken({ OPENARK_SERVER_TOKEN: " abc " }, "/nonexistent/openark-token")).toBe("abc");
    expect(readToken({ STAGING_TOKEN: "stg-123" }, "/nonexistent/openark-token", { name: "staging", url: "https://staging.example", prod: false, tokenEnv: "STAGING_TOKEN" })).toBe("stg-123");
    expect(() => readToken({}, "/nonexistent/openark-token")).toThrow("token-sync");
  });

  test("parseTargetFlags handles --prod, --target, --target=, and conflicts", () => {
    expect(parseTargetFlags(["--prod", "settings", "set", "X", "1"])).toEqual({ targetName: undefined, explicitProd: true, rest: ["settings", "set", "X", "1"] });
    expect(parseTargetFlags(["settings", "set", "X", "1", "--prod"])).toEqual({ targetName: undefined, explicitProd: true, rest: ["settings", "set", "X", "1"] });
    expect(parseTargetFlags(["--target", "staging", "status"])).toEqual({ targetName: "staging", explicitProd: false, rest: ["status"] });
    expect(parseTargetFlags(["--target=staging", "status"])).toEqual({ targetName: "staging", explicitProd: false, rest: ["status"] });
    expect(parseTargetFlags(["--target", "prod", "--prod", "status"])).toEqual({ targetName: "prod", explicitProd: true, rest: ["status"] });
    expect(() => parseTargetFlags(["--target", "staging", "--prod", "status"])).toThrow("Conflicting flags");
    expect(() => parseTargetFlags(["--target"])).toThrow("Missing value for --target");
  });

  test("loadTargets and resolveTarget resolve built-in prod, servers.json, and env", () => {
    const dir = mkdtempSync(join(tmpdir(), "openark-targets-"));
    try {
      const file = join(dir, "servers.json");
      writeFileSync(
        file,
        JSON.stringify({
          staging: "https://staging.example.com/",
          canary: { url: "https://canary.example.com", prod: false, tokenEnv: "CANARY_TOKEN" },
          live: { url: `${DEFAULT_URL}/` },
        }),
      );
      const targets = loadTargets(file);
      expect(targets.prod).toEqual({ name: "prod", url: DEFAULT_URL, prod: true });
      expect(targets.staging).toEqual({ name: "staging", url: "https://staging.example.com", prod: false });
      expect(targets.canary).toEqual({ name: "canary", url: "https://canary.example.com", prod: false, tokenEnv: "CANARY_TOKEN" });
      expect(targets.live.prod).toBe(true);

      expect(resolveTarget({ explicitProd: false }, {}, file).name).toBe("prod");
      expect(resolveTarget({ explicitProd: true }, {}, file)).toEqual({ name: "prod", url: DEFAULT_URL, prod: true });
      expect(resolveTarget({ targetName: "staging", explicitProd: false }, {}, file).url).toBe("https://staging.example.com");
      expect(resolveTarget({ explicitProd: false }, { OPENARK_SERVER_TARGET: "canary" }, file).name).toBe("canary");
      expect(resolveTarget({ explicitProd: false }, { OPENARK_SERVER_URL: "https://dev.local:8080/" }, file)).toEqual({
        name: "custom",
        url: "https://dev.local:8080",
        prod: false,
      });
      expect(resolveTarget({ explicitProd: false }, { OPENARK_SERVER_URL: DEFAULT_URL }, file).prod).toBe(true);
      expect(() => resolveTarget({ targetName: "missing", explicitProd: false }, {}, file)).toThrow("Unknown server target 'missing'");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("isReadOnlyCommand classifies read-only vs mutating commands strictly", () => {
    for (const ro of ["status", "players", "settings get", "settings history", "mods status", "backups", "logs", "gate state", "dinos"]) {
      expect(isReadOnlyCommand(ro)).toBe(true);
    }
    expect(isReadOnlyCommand("staging", { args: ["status"] })).toBe(true);
    expect(isReadOnlyCommand("staging", { args: ["up"] })).toBe(false);
    expect(isReadOnlyCommand("gate", { args: ["log", "10"] })).toBe(true);
    expect(isReadOnlyCommand("gate", { args: ["unblock", "abc"] })).toBe(false);
    expect(isReadOnlyCommand("restore creature", { args: ["Rex", "--list"] })).toBe(true);
    expect(isReadOnlyCommand("restore creature", { args: ["Rex"] })).toBe(false);
    for (const mut of ["settings set", "settings put", "settings undo", "mods add", "mods remove", "restart", "restore-map", "backup restore", "unknown-future-cmd"]) {
      expect(isReadOnlyCommand(mut)).toBe(false);
    }
  });

  test("prod guard blocks mutating CLI commands without --prod and logs [PROD] on prod actions", async () => {
    const prod: ServerTarget = { name: "prod", url: DEFAULT_URL, prod: true };
    const staging: ServerTarget = { name: "staging", url: "https://staging.example.com", prod: false };
    const notices: string[] = [];

    // Mutating on prod without --prod is rejected before any network call
    const p1 = fakeClient(() => "ok", prod);
    await expect(runCli(p1.client, ["settings", "set", "X", "1"], { notice: (l) => notices.push(l) })).rejects.toThrow("without explicit --prod");
    await expect(runCli(p1.client, ["restart", "island"], { notice: (l) => notices.push(l) })).rejects.toThrow("without explicit --prod");
    expect(p1.calls).toHaveLength(0);

    // Read-only on prod without --prod passes and emits [PROD]
    const p2 = fakeClient(() => "online", prod);
    expect(await runCli(p2.client, ["status"], { notice: (l) => notices.push(l) })).toBe("online");
    expect(await runCli(p2.client, ["settings", "get"], { notice: (l) => notices.push(l) })).toBe("online");
    expect(notices).toEqual([`[PROD] ${DEFAULT_URL} -> status`, `[PROD] ${DEFAULT_URL} -> settings get`]);

    // Mutating on prod WITH --prod passes and emits [PROD]
    notices.length = 0;
    const p3 = fakeClient(() => "saved", prod);
    expect(await runCli(p3.client, ["--prod", "settings", "set", "X", "1"], { notice: (l) => notices.push(l) })).toBe("saved");
    expect(notices).toEqual([`[PROD] ${DEFAULT_URL} -> settings set`]);
    expect(p3.calls).toHaveLength(1);

    // Mutating on non-prod staging without --prod passes with no [PROD] notice
    notices.length = 0;
    const s1 = fakeClient(() => "saved", staging);
    expect(await runCli(s1.client, ["settings", "set", "X", "1"], { notice: (l) => notices.push(l) })).toBe("saved");
    expect(notices).toEqual([]);
    expect(s1.calls).toHaveLength(1);
  });

  test("prod guard protects mutating MCP tool calls without explicitProd", async () => {
    const prod: ServerTarget = { name: "prod", url: DEFAULT_URL, prod: true };
    const notices: string[] = [];
    const { client, calls } = fakeClient(() => ({ ok: true }), prod);

    const blocked = (await handleMcp(
      client,
      { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "settings_set", arguments: { name: "X", value: "1" } } },
      { notice: (l) => notices.push(l) },
    )) as any;
    expect(blocked.result.isError).toBe(true);
    expect(blocked.result.content[0].text).toContain("without explicit --prod");
    expect(calls).toHaveLength(0);

    const ro = (await handleMcp(
      client,
      { jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "status", arguments: {} } },
      { notice: (l) => notices.push(l) },
    )) as any;
    expect(ro.result.isError).toBe(false);
    expect(notices).toEqual([`[PROD] ${DEFAULT_URL} -> status`]);

    const allowed = (await handleMcp(
      client,
      { jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "settings_set", arguments: { name: "X", value: "1" } } },
      { explicitProd: true, notice: (l) => notices.push(l) },
    )) as any;
    expect(allowed.result.isError).toBe(false);
    expect(calls).toHaveLength(2);
  });
});
