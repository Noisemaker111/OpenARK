#!/usr/bin/env bun
// The server is one file: server.json at the top of this repo (maps, which of them run, mods, settings).
//
//   openark plan            what the running game does not have as the file says, read from the game's own memory
//   openark apply           change only that, players staying on; fails and says what is left if something did not take
//   openark plan --json     the same as JSON (both)
//
// The website edits the same file. GitHub takes its edits into the repo (`pull`, .github/workflows/server-file.yml).
import { readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { DEFAULT_URL, followJob, httpClient } from "./server-mcp.ts";

export const SERVER_FILE = join(resolve(import.meta.dir, ".."), "server.json");

type Json = null | boolean | number | string | Json[] | { [k: string]: Json };
type Doc = { [k: string]: Json };
const isDoc = (v: unknown): v is Doc => typeof v === "object" && v !== null && !Array.isArray(v);
const same = (a: Json | undefined, b: Json | undefined) => JSON.stringify(a) === JSON.stringify(b);

/** Two edits of `base` in one file: a value the repo changed is the repo's, any other is the box's (`server_file.blood`). */
export function mergedServerFile(base: Doc, box: Doc, repo: Doc): Doc {
  const out: Doc = {};
  for (const k of new Set([...Object.keys(repo), ...Object.keys(box)])) {
    const [b, x, r] = [base[k], box[k], repo[k]];
    if (isDoc(x) && isDoc(r)) out[k] = mergedServerFile(isDoc(b) ? b : {}, x, r);
    else {
      const v = same(b, r) ? x : r;
      if (v !== undefined) out[k] = v;
    }
  }
  return out;
}

const text = (d: Doc) => `${JSON.stringify(d, null, 2)}\n`;

/** Names what must never be in the public file. */
export function privateParts(d: Doc): string[] {
  const out: string[] = [];
  const walk = (v: Json, path: string[]) => {
    if (!isDoc(v)) return;
    for (const [k, x] of Object.entries(v)) {
      const name = k.split("|").pop()!.toLowerCase();
      if (/password|token|secret|email|admins|people|extra_ini/.test(name) || name.endsWith("url") || name.endsWith("port") || name.endsWith("_host")) out.push([...path, k].join(" > "));
      walk(x, [...path, k]);
    }
  };
  walk(d, []);
  return out;
}

/** Takes the website's edits since the box last took the repo's file. True when the repo's file changed. */
export async function pull(url = DEFAULT_URL, file = SERVER_FILE): Promise<boolean> {
  const res = await fetch(`${url}/api/server.json`, { signal: AbortSignal.timeout(20_000) });
  // A server that has not taken this build yet has no such page, so it has no edits to give.
  if (res.status === 404) return false;
  if (!res.ok) throw new Error(`the server answered ${res.status} for its file`);
  const got = (await res.json()) as { base: Json; file: Json };
  // Before its first `apply` the box has no version of ours to compare with.
  if (!isDoc(got.base) || !isDoc(got.file)) return false;
  const repo = JSON.parse(readFileSync(file, "utf8")) as Doc;
  const next = mergedServerFile(got.base, got.file, repo);
  const bad = privateParts(next);
  if (bad.length) throw new Error(`the server's file holds what must stay private: ${bad.join(", ")}`);
  if (text(next) === text(repo)) return false;
  writeFileSync(file, text(next));
  return true;
}

interface Difference { map: string; what: string; file: string; game: string; fix: string }

export const lineOf = (d: Difference) => `  ${d.map}: ${d.what} is ${d.game}${d.file ? `, the file says ${d.file}` : ""}  [${d.fix}]`;

async function main(args: string[]): Promise<number> {
  const [verb] = args;
  if (verb === "pull") {
    console.log((await pull()) ? "server.json took the website's edits" : "no new edits from the website");
    return 0;
  }
  if (verb !== "plan" && verb !== "apply") {
    console.log(readFileSync(import.meta.path, "utf8").split("\n").slice(1, 9).map((l) => l.replace(/^\/\/ ?/, "")).join("\n"));
    return verb === "--help" ? 0 : 2;
  }
  const client = httpClient();
  const file = JSON.parse(readFileSync(SERVER_FILE, "utf8")) as Doc;
  const out = (await client.call(`/api/v1/${verb}`, { file })) as { differences?: Difference[]; changed?: string[]; note?: string; jobs?: number[] };
  if (args.includes("--json")) {
    console.log(JSON.stringify(out, null, 2));
    return 0;
  }
  if (verb === "plan") {
    console.log(out.differences!.length ? out.differences!.map(lineOf).join("\n") : "the running game is what server.json says");
    return 0;
  }
  for (const l of [...(out.changed ?? []), out.note].filter(Boolean)) console.log(l);
  let ok = true;
  for (const id of out.jobs ?? []) ok = (await followJob(client, id, console.log)).ok === true && ok;
  console.log(ok ? "applied" : "a map job failed (above)");
  return ok ? 0 : 1;
}

if (import.meta.main) {
  try {
    process.exit(await main(process.argv.slice(2)));
  } catch (e) {
    console.error(`server file: ${(e as Error).message}`);
    process.exit(1);
  }
}
