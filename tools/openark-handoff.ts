// openark-handoff.ts — List/read ephemeral handoff docs under %TEMP%/opencode/openark-handoffs.
// Quick same-repo jobs use a concise inline prompt; handoff docs are for big, cross-repo or
// multi-hour tracks and are never tracked in Git.
import { readdirSync, statSync } from "node:fs";
import { readFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { parseArgs } from "node:util";

export const HANDOFF_NOTE = "quick same-repo jobs use a concise inline prompt instead of a handoff doc";
export const handoffUsage =
  "openark handoff --list | openark handoff <slug> [--json]  (%TEMP%/opencode/openark-handoffs; quick same-repo jobs use a concise inline prompt)";

export interface HandoffEntry {
  slug: string;
  path: string;
  bytes: number;
  modified: string;
}

/** Ephemeral handoff docs live under %TEMP%/opencode/openark-handoffs (never tracked in Git). */
export function defaultHandoffDir(env: NodeJS.ProcessEnv = process.env): string {
  return env.OPENARK_HANDOFF_DIR || path.join(os.tmpdir(), "opencode", "openark-handoffs");
}

export function listHandoffDocs(dir: string): HandoffEntry[] {
  const out: HandoffEntry[] = [];
  let entries: import("node:fs").Dirent[];
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return out;
  }
  for (const e of entries) {
    if (!e.isFile() || !e.name.endsWith(".md")) continue;
    const slug = e.name.slice(0, -3);
    const p = path.join(dir, e.name);
    try {
      const st = statSync(p);
      out.push({ slug, path: p, bytes: st.size, modified: st.mtime.toISOString() });
    } catch {
      // vanished mid-scan
    }
  }
  return out.sort((a, b) => a.slug.localeCompare(b.slug));
}

export async function cmdHandoff(args: string[], dir: string = defaultHandoffDir()): Promise<number> {
  let json = args.includes("--json");
  const fail = (error: string, code: number) => {
    if (json) console.log(JSON.stringify({ error }));
    else console.error(`openark handoff: ${error}`);
    return code;
  };

  let list = false;
  let slug: string | undefined;
  try {
    const parsed = parseArgs({
      args, allowPositionals: true,
      options: {
        list: { type: "boolean" },
        json: { type: "boolean" },
        help: { type: "boolean", short: "h" },
      },
    });
    json = parsed.values.json ?? false;
    if (parsed.values.help) {
      console.log(`${handoffUsage}\n${HANDOFF_NOTE}.`);
      return 0;
    }
    list = parsed.values.list ?? false;
    if (parsed.positionals.length > 1) return fail(handoffUsage, 2);
    slug = parsed.positionals[0];
    if (list && slug !== undefined) return fail("--list takes no slug", 2);
    if (!list && slug === undefined) return fail(handoffUsage, 2);
  } catch (error) {
    return fail((error as Error).message, 2);
  }

  try {
    if (list) {
      const docs = listHandoffDocs(dir);
      if (json) {
        console.log(JSON.stringify({ dir, handoffs: docs, note: HANDOFF_NOTE }, null, 1));
        return 0;
      }
      console.log(`handoff docs in ${dir}${docs.length ? ":" : " (none)"}`);
      for (const d of docs) console.log(`  ${d.slug}  ${d.bytes} B  ${d.modified}`);
      console.log(`note: ${HANDOFF_NOTE}`);
      return 0;
    }

    const raw = slug!.endsWith(".md") ? slug!.slice(0, -3) : slug!;
    if (!raw || raw.includes("..") || !/^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(raw)) {
      return fail(`invalid slug "${slug}" (letters, digits, dot, dash, underscore only)`, 2);
    }
    const file = path.join(dir, `${raw}.md`);
    let text: string;
    try {
      text = await readFile(file, "utf8");
    } catch {
      return fail(`no handoff doc "${raw}" in ${dir}`, 1);
    }
    if (json) {
      console.log(JSON.stringify({ slug: raw, path: file, text, note: HANDOFF_NOTE }, null, 1));
      return 0;
    }
    process.stdout.write(text.endsWith("\n") ? text : `${text}\n`);
    return 0;
  } catch (error) {
    return fail((error as Error).message, 1);
  }
}
