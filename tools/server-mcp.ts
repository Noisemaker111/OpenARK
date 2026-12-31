#!/usr/bin/env bun
// server-mcp.ts — the ARK server's command table from this PC, over HTTPS (no SSH).
//
//   openark server                      the cluster at a glance (`ark status`)
//   openark server help                 every command (read live from GET /api/v1)
//   openark server <words> [args] [--json]
//                                       e.g. openark server settings set TamingSpeedMultiplier 3 --map island --dry-run
//   openark server mcp                  MCP stdio server with every command as a tool
//   openark server token-sync           copy the owner token from the box once (over SSH)
//
// The commands, their args and their text output all come from the panel's table
// (ark-render/crates/panel/src/api, `GET /api/v1`); nothing here names a command except
// `job wait`, which follows jobs. Token: OPENARK_SERVER_TOKEN or ~/.openark/secrets/ark-panel-token.
// URL: --target <name> (from ~/.openark/servers.json), --prod, OPENARK_SERVER_TARGET,
// or OPENARK_SERVER_URL (default target: `prod` -> https://gameservers.noisemakerjon.com).
// Mutating commands against prod require explicit `--prod`.
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";

export const DEFAULT_URL = "https://gameservers.noisemakerjon.com";
export const TOKEN_FILE = join(homedir(), ".openark", "secrets", "ark-panel-token");
export const SERVERS_FILE = join(homedir(), ".openark", "servers.json");
const ACTOR = "openark server (PC)";

export interface ServerTarget {
  name: string;
  url: string;
  prod: boolean;
  tokenEnv?: string;
  tokenFile?: string;
}

export interface TargetFlags {
  targetName?: string;
  explicitProd: boolean;
  rest: string[];
}

export interface TargetConfigEntry {
  url: string;
  prod?: boolean;
  tokenEnv?: string;
  tokenFile?: string;
}

const normalizeUrl = (url: string) => url.trim().replace(/\/+$/, "");

/** Read named server targets from `~/.openark/servers.json` (plus built-in `prod`). */
export function loadTargets(file = SERVERS_FILE): Record<string, ServerTarget> {
  const targets: Record<string, ServerTarget> = {
    prod: { name: "prod", url: DEFAULT_URL, prod: true },
  };
  if (!existsSync(file)) return targets;
  let parsed: unknown;
  try {
    parsed = JSON.parse(readFileSync(file, "utf8"));
  } catch (e) {
    throw new Error(`Invalid JSON in ${file}: ${(e as Error).message}`);
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error(`Invalid ${file}: expected a JSON object mapping target names to URLs or target objects`);
  }
  for (const [name, raw] of Object.entries(parsed as Record<string, unknown>)) {
    if (typeof raw === "string") {
      const url = normalizeUrl(raw);
      if (!url) throw new Error(`Invalid target '${name}' in ${file}: empty URL`);
      targets[name] = { name, url, prod: name === "prod" || url === normalizeUrl(DEFAULT_URL) };
    } else if (raw && typeof raw === "object" && !Array.isArray(raw)) {
      const entry = raw as Partial<TargetConfigEntry>;
      if (typeof entry.url !== "string" || !normalizeUrl(entry.url)) {
        throw new Error(`Invalid target '${name}' in ${file}: missing url`);
      }
      const url = normalizeUrl(entry.url);
      targets[name] = {
        name,
        url,
        prod: typeof entry.prod === "boolean" ? entry.prod : name === "prod" || url === normalizeUrl(DEFAULT_URL),
        ...(entry.tokenEnv ? { tokenEnv: entry.tokenEnv } : {}),
        ...(entry.tokenFile ? { tokenFile: entry.tokenFile } : {}),
      };
    } else {
      throw new Error(`Invalid target '${name}' in ${file}: expected URL string or object`);
    }
  }
  return targets;
}

/** Extract `--prod` and `--target <name>` / `--target=<name>` from argv, preserving other args. */
export function parseTargetFlags(argv: string[]): TargetFlags {
  let targetName: string | undefined;
  let explicitProd = false;
  const rest: string[] = [];
  for (let i = 0; i < argv.length; i++) {
    const tok = argv[i];
    if (tok === "--") {
      rest.push(...argv.slice(i));
      break;
    }
    if (tok === "--prod") {
      explicitProd = true;
      continue;
    }
    if (tok === "--target") {
      i++;
      if (i >= argv.length || !argv[i]) throw new Error("Missing value for --target");
      targetName = argv[i];
      continue;
    }
    if (tok.startsWith("--target=")) {
      const val = tok.slice("--target=".length).trim();
      if (!val) throw new Error("Missing value for --target");
      targetName = val;
      continue;
    }
    rest.push(tok);
  }
  if (explicitProd && targetName && targetName !== "prod") {
    throw new Error(`Conflicting flags: --prod cannot be combined with --target ${targetName}`);
  }
  return { targetName, explicitProd, rest };
}

/** Resolve the active ServerTarget from CLI flags, env vars, and `~/.openark/servers.json`. */
export function resolveTarget(
  flags: Pick<TargetFlags, "targetName" | "explicitProd">,
  env: Record<string, string | undefined> = process.env,
  file = SERVERS_FILE,
): ServerTarget {
  const targets = loadTargets(file);
  const prodUrl = normalizeUrl(targets.prod?.url ?? DEFAULT_URL);
  const requested = flags.targetName?.trim() || (flags.explicitProd ? "prod" : undefined) || env.OPENARK_SERVER_TARGET?.trim();
  if (requested) {
    const found = targets[requested];
    if (!found) {
      const known = Object.keys(targets).sort().join(", ");
      throw new Error(`Unknown server target '${requested}' (configured in ${file}: ${known})`);
    }
    return found;
  }
  const envUrl = env.OPENARK_SERVER_URL?.trim();
  if (envUrl) {
    const url = normalizeUrl(envUrl);
    const matching = Object.values(targets).find((t) => normalizeUrl(t.url) === url);
    if (matching) return matching;
    return { name: url === prodUrl ? "prod" : "custom", url, prod: url === prodUrl };
  }
  return targets.prod;
}

const READ_ONLY_COMMANDS = new Set([
  "status",
  "players",
  "client-feed",
  "dinos",
  "logs",
  "job wait",
  "settings get",
  "settings history",
  "mods status",
  "workshop search",
  "workshop info",
  "backups",
  "env",
  "wait",
  "diag-reports",
  "testmap list",
  "testmap status",
  "gate state",
  "save-census",
  "friends list",
  "people",
]);

/** True if a panel command only reads state (default: false / mutating). */
export function isReadOnlyCommand(cmdName: string, body: Record<string, unknown> = {}): boolean {
  if (READ_ONLY_COMMANDS.has(cmdName)) return true;
  const args = Array.isArray(body.args) ? body.args.map(String) : [];
  const first = args[0] ?? (typeof body.action === "string" ? body.action : "");
  if (cmdName === "staging") return first === "status";
  if (cmdName === "gate") return first === "" || first === "status" || first === "log";
  if (cmdName === "release") return first === "status" || first === "watch";
  if (cmdName === "restore creature") return args.includes("--list");
  if (cmdName === "vigil") return ["status", "players", "inspect", "watch"].includes(first);
  return false;
}

/** Refuse mutating calls against a production target unless `--prod` was passed explicitly. */
export function assertTargetAllowed(cmdName: string, body: Record<string, unknown>, target: ServerTarget | undefined, explicitProd: boolean): void {
  if (!target?.prod) return;
  if (isReadOnlyCommand(cmdName, body)) return;
  if (explicitProd) return;
  throw new Error(
    `Refusing mutating command \`${cmdName}\` against production (${target.name}: ${target.url}) without explicit --prod. Re-run with --prod or target a non-prod server with --target <name>.`,
  );
}

export type ArgKind = "flag" | "text" | "number" | "json" | "positional" | "optional" | "words" | "rest";
export interface ArgSpec {
  name: string;
  key: string;
  kind: ArgKind;
  help: string;
}
export interface CommandRow {
  name: string;
  path: string;
  mcp: string;
  summary: string;
  usage: string;
  job: boolean;
  remote: boolean;
  args: ArgSpec[];
  inputSchema: Record<string, unknown>;
}
export interface Table {
  version: number;
  commands: CommandRow[];
}

/** The command whose words are the longest prefix of `words`. */
export function matchWords(table: Table, words: string[]): { cmd: CommandRow; n: number } | null {
  let best: { cmd: CommandRow; n: number } | null = null;
  for (const cmd of table.commands) {
    const parts = cmd.name.split(" ");
    if (words.length >= parts.length && parts.every((p, i) => p === words[i]) && (!best || parts.length > best.n)) {
      best = { cmd, n: parts.length };
    }
  }
  return best;
}

const isBare = (a: ArgSpec) => ["positional", "optional", "words", "rest"].includes(a.kind);

/** Same rules as `parse_command_args` in ark-render/crates/panel/src/api/args.rs. */
export function parseArgs(specs: ArgSpec[], tokens: string[]): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  const bare = specs.filter(isBare);
  let next = 0;
  let words: { spec: ArgSpec; buf: string[] } | null = null;
  for (let i = 0; i < tokens.length; i++) {
    const tok = tokens[i];
    const flag = tok.startsWith("--") && tok.length > 2 ? tok.slice(2) : null;
    const flagName = flag?.split("=")[0];
    const spec = flag ? specs.find((a) => a.name === flagName && !isBare(a)) : undefined;
    if (flag && spec) {
      const inline = flag.includes("=") ? flag.slice(flag.indexOf("=") + 1) : undefined;
      if (spec.kind === "flag") {
        if (inline !== undefined) throw new Error(`--${spec.name} takes no value`);
        out[spec.key] = true;
        continue;
      }
      let raw = inline;
      if (raw === undefined) {
        i++;
        if (i >= tokens.length) throw new Error(`Missing value for --${spec.name}`);
        raw = tokens[i];
      }
      if (spec.kind === "number") {
        if (!/^\d+$/.test(raw)) throw new Error(`--${spec.name} needs a number, got '${raw}'`);
        out[spec.key] = Number(raw);
      } else if (spec.kind === "json") {
        try {
          out[spec.key] = JSON.parse(raw);
        } catch (e) {
          throw new Error(`--${spec.name} needs JSON (${(e as Error).message})`);
        }
      } else out[spec.key] = raw;
      continue;
    }
    if (words) {
      words.buf.push(tok);
      continue;
    }
    const pending = bare[next];
    if (flag && pending?.kind !== "rest") throw new Error(`Unknown argument: ${tok}`);
    if (!pending) throw new Error(`Unexpected argument: ${tok}`);
    next++;
    if (pending.kind === "words") words = { spec: pending, buf: [tok] };
    else if (pending.kind === "rest") {
      out[pending.key] = tokens.slice(i);
      break;
    } else out[pending.key] = tok;
  }
  if (words) out[words.spec.key] = words.buf.join(" ");
  const missing = bare.slice(next).find((a) => a.kind === "positional" || a.kind === "words");
  if (missing) throw new Error(`Missing <${missing.name}>`);
  return out;
}

export interface Client {
  target?: ServerTarget;
  table(): Promise<Table>;
  /** POST /api/v1/...; `text` asks for the same text `ark` prints. */
  call(path: string, body: unknown, text?: boolean): Promise<unknown>;
}

export function readToken(env: Record<string, string | undefined> = process.env, file = TOKEN_FILE, target?: ServerTarget): string {
  const targetEnv = target?.tokenEnv ? env[target.tokenEnv]?.trim() : "";
  const targetFile = target?.tokenFile && existsSync(target.tokenFile) ? readFileSync(target.tokenFile, "utf8").trim() : "";
  const t = targetEnv || targetFile || env.OPENARK_SERVER_TOKEN?.trim() || (existsSync(file) ? readFileSync(file, "utf8").trim() : "");
  if (!t) {
    const hint = target?.tokenEnv ? ` or set ${target.tokenEnv}` : "";
    throw new Error(`no server token: run \`openark server token-sync\` (writes ${file}) or set OPENARK_SERVER_TOKEN${hint}`);
  }
  return t;
}

export function httpClient(url = process.env.OPENARK_SERVER_URL || DEFAULT_URL, token = readToken(), target?: ServerTarget): Client {
  const base = url.replace(/\/+$/, "");
  const headers = { Authorization: `Bearer ${token}`, "X-Ark-Actor": ACTOR };
  let cached: Table | null = null;
  const fail = async (res: Response) => {
    const body = await res.text();
    let msg = body;
    try {
      msg = (JSON.parse(body) as { error?: string }).error ?? body;
    } catch {}
    return new Error(`${msg || res.statusText} (HTTP ${res.status})`);
  };
  return {
    ...(target ? { target } : {}),
    async table() {
      if (cached) return cached;
      const res = await fetch(`${base}/api/v1`, { headers });
      if (res.status === 404) throw new Error(`${base} has no /api/v1 yet (the panel there predates the command table)`);
      if (!res.ok) throw await fail(res);
      cached = (await res.json()) as Table;
      return cached;
    },
    async call(path, body, text = false) {
      const res = await fetch(`${base}${path}`, {
        method: "POST",
        headers: { ...headers, "Content-Type": "application/json", Accept: text ? "text/plain" : "application/json" },
        body: JSON.stringify(body ?? {}),
      });
      if (!res.ok) throw await fail(res);
      return text ? await res.text() : await res.json();
    },
  };
}

interface JobView {
  running: boolean;
  ok: boolean | null;
  name: string;
  log: string[];
  shown: number;
}

/** Follows a job to its end with `job wait` long-polls, handing each log line to `line`. */
export async function followJob(client: Client, id: number, line: (l: string) => void): Promise<JobView> {
  let shown = 0;
  for (;;) {
    const j = (await client.call("/api/v1/job/wait", { id: String(id), since: shown, timeout_s: 25 })) as JobView;
    for (const l of j.log ?? []) line(l);
    shown = j.shown ?? shown;
    if (!j.running) {
      if (j.ok !== true) throw new Error(`${j.name} failed`);
      return j;
    }
  }
}

export function usageText(): string {
  return [
    "Usage: openark server [--prod|--target <name>] <command> [args...]",
    "  openark server help                     every command, read from the server",
    "  openark server mcp                      MCP stdio server: every command as a tool",
    "  openark server token-sync               copy the owner token from the box (SSH, once)",
    "Targeting: --target <name> (from ~/.openark/servers.json) or --prod (required for mutating prod commands).",
    "Add --json for raw output. Terminal-only commands (logs follow, testmap hold) need `openark vps sh`.",
  ].join("\n");
}

export function helpText(table: Table): string {
  const lines = table.commands.map((c) => {
    const usage = c.usage.replace(/^ark /, "openark server ");
    return usage.length > 44 ? `${usage}\n${" ".repeat(46)}${c.summary}` : `${usage.padEnd(46)}${c.summary}`;
  });
  return [
    ...lines,
    "",
    "openark server mcp                            MCP stdio server: every command above as a tool",
    "openark server token-sync                     copy the owner token from the box (SSH, once)",
    "Targeting: --target <name> (from ~/.openark/servers.json) or --prod (required for mutating prod commands).",
    "Add --json for raw output. Terminal-only commands (logs follow, testmap hold) need `openark vps sh`.",
  ].join("\n");
}

export interface RunCliOptions {
  target?: ServerTarget;
  explicitProd?: boolean;
  notice?: (line: string) => void;
}

/** `openark server <words...>`: returns the text to print. */
export async function runCli(client: Client, argv: string[], options: RunCliOptions = {}): Promise<string> {
  const flags = parseTargetFlags(argv);
  const target = options.target ?? client.target;
  const explicitProd = options.explicitProd ?? flags.explicitProd;
  const notice = options.notice ?? ((line: string) => console.error(line));
  const table = await client.table();
  const cmdArgv = flags.rest.length === 0 ? ["status"] : flags.rest;
  if (["help", "--help", "-h"].includes(cmdArgv[0])) return helpText(table);
  const m = matchWords(table, cmdArgv);
  if (!m) throw new Error(`unknown command: ${cmdArgv.join(" ")}\n\n${helpText(table)}`);
  const { cmd } = m;
  if (!cmd.remote) throw new Error(`\`ark ${cmd.name}\` needs a terminal on the box: openark vps sh --cmd "ark ${cmd.name} ..."`);
  let rest = cmdArgv.slice(m.n);
  const hasOwnJson = cmd.args.some((a) => a.name === "json" || a.kind === "rest");
  const raw = rest.includes("--json") && !hasOwnJson;
  if (raw) rest = rest.filter((t) => t !== "--json");
  const body = parseArgs(cmd.args, rest);
  assertTargetAllowed(cmd.name, body, target, explicitProd);
  if (target?.prod) {
    notice(`[PROD] ${target.url} -> ${cmd.name}`);
  }
  if (cmd.job || raw) {
    const out = (await client.call(cmd.path, body)) as { job?: number; output?: string };
    if (raw) return JSON.stringify(out, null, 2);
    if (typeof out.job === "number") {
      const j = await followJob(client, out.job, (l) => console.log(`  ${l}`));
      return `${j.name}: done`;
    }
    return JSON.stringify(out, null, 2);
  }
  return String(await client.call(cmd.path, body, true));
}

// ---------- MCP (stdio JSON-RPC 2.0, one message per line) ----------

const PROTOCOL_VERSION = "2025-06-18";

type Rpc = { jsonrpc?: string; id?: unknown; method?: string; params?: Record<string, unknown> };

export interface McpOptions {
  explicitProd?: boolean;
  notice?: (line: string) => void;
}

export async function handleMcp(client: Client, msg: Rpc, options: McpOptions = {}): Promise<unknown | null> {
  if (msg.id === undefined) return null;
  const reply = (result: unknown) => ({ jsonrpc: "2.0", id: msg.id, result });
  const error = (code: number, message: string) => ({ jsonrpc: "2.0", id: msg.id, error: { code, message } });
  switch (msg.method) {
    case "initialize":
      return reply({
        protocolVersion: (msg.params?.protocolVersion as string) ?? PROTOCOL_VERSION,
        capabilities: { tools: { listChanged: false } },
        serverInfo: { name: "ark-server", version: "1" },
        instructions:
          "Run the ARK: Survival Evolved cluster from this PC: status, players, start/stop/restart/save maps, say, run (admin command with output), logs, settings get/set (live on running maps; try --dry-run first), mods add/remove/status, dinos, backups, testmaps, stage/promote/release/rollback through the production gate. Job commands return when the job ends.",
      });
    case "ping":
      return reply({});
    case "tools/list": {
      const table = await client.table();
      return reply({
        tools: table.commands.filter((c) => c.remote).map((c) => ({ name: c.mcp, title: `ark ${c.name}`, description: c.summary, inputSchema: c.inputSchema })),
      });
    }
    case "tools/call": {
      const table = await client.table();
      const name = msg.params?.name as string;
      const cmd = table.commands.find((c) => c.mcp === name && c.remote);
      if (!cmd) return error(-32602, `Unknown tool: ${name}`);
      const args = (msg.params?.arguments as Record<string, unknown> | undefined) ?? {};
      try {
        assertTargetAllowed(cmd.name, args, client.target, options.explicitProd ?? false);
        if (client.target?.prod) (options.notice ?? ((line: string) => console.error(line)))(`[PROD] ${client.target.url} -> ${cmd.name}`);
        let out = (await client.call(cmd.path, args)) as Record<string, unknown>;
        if (cmd.job && typeof out.job === "number") {
          const log: string[] = [];
          const j = await followJob(client, out.job, (l) => log.push(l)).catch((e: Error) => {
            throw new Error(`${e.message}:\n${log.join("\n")}`);
          });
          out = { job: out.job, name: j.name, ok: j.ok, log };
        }
        const text = typeof out.output === "string" ? out.output : JSON.stringify(out, null, 2);
        return reply({ content: [{ type: "text", text }], structuredContent: out, isError: false });
      } catch (e) {
        return reply({ content: [{ type: "text", text: (e as Error).message }], isError: true });
      }
    }
    default:
      return error(-32601, `Method not found: ${msg.method}`);
  }
}

async function serveMcp(client: Client, options: McpOptions = {}) {
  const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
  for await (const line of rl) {
    if (!line.trim()) continue;
    let msg: Rpc;
    try {
      msg = JSON.parse(line) as Rpc;
    } catch (e) {
      process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", id: null, error: { code: -32700, message: `Parse error: ${(e as Error).message}` } })}\n`);
      continue;
    }
    const r = await handleMcp(client, msg, options).catch((e: Error) => ({ jsonrpc: "2.0", id: msg.id, error: { code: -32603, message: e.message } }));
    if (r) process.stdout.write(`${JSON.stringify(r)}\n`);
  }
}

async function tokenSync() {
  const { sshRun } = await import("../ark-render/tools/lib/ssh.ts");
  const r = await sshRun("cat /srv/ark/.token", { capture: true });
  const token = String(r.stdout).trim();
  if (r.status !== 0 || !/^[A-Za-z0-9_-]{16,}$/.test(token)) throw new Error(`could not read /srv/ark/.token over SSH (status ${r.status}): ${String(r.stderr).trim()}`);
  mkdirSync(dirname(TOKEN_FILE), { recursive: true });
  writeFileSync(TOKEN_FILE, `${token}\n`, { mode: 0o600 });
  try {
    chmodSync(TOKEN_FILE, 0o600);
  } catch {}
  return `wrote ${TOKEN_FILE}`;
}

if (import.meta.main) {
  const rawArgv = process.argv.slice(2);
  try {
    const flags = parseTargetFlags(rawArgv);
    const argv = flags.rest;
    if (argv[0] === "--help" || argv[0] === "-h") console.log(usageText());
    else if (argv[0] === "token-sync") console.log(await tokenSync());
    else {
      const target = resolveTarget(flags);
      const token = readToken(process.env, TOKEN_FILE, target);
      const client = httpClient(target.url, token, target);
      if (argv[0] === "mcp") {
        if (target.prod) console.error(`[PROD] MCP server targeting ${target.url}`);
        await serveMcp(client, { explicitProd: flags.explicitProd });
      } else {
        const text = await runCli(client, argv, { target, explicitProd: flags.explicitProd });
        if (text) console.log(text);
      }
    }
  } catch (e) {
    console.error((e as Error).message);
    process.exit(1);
  }
}
