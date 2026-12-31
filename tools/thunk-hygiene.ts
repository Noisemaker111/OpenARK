// Check implementations separately from the registry of recognized names.
// Compare each name and result with the merge base so removing one constant
// cannot pay for adding a different one.
import { spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";

export interface ConstantArm { name: string; line: number; result: string }

function constant(tokens: string[]): boolean {
  // A literal constructor, possibly returned from a block. Calls, reads and
  // assignments are not assumed to be pure just because the last value is None.
  if (tokens.some(t => t.startsWith('"') && t.includes("$"))) return false;
  return tokens.every((t, i) =>
    /^(?:[(){}.,:;\[\]+-]|return|true|false|\d[\w.]*|".*"|[A-Z]\w*)$/.test(t)
    || tokens[i + 1] === ":" || (t === "zero" && tokens[i - 1] === "."));
}

export function constantArms(source: string): ConstantArm[] {
  const out: ConstantArm[] = [];
  const tokens = [...source.matchAll(/\/\/[^\n]*|\/\*[\s\S]*?\*\/|"(?:\\.|[^"\\])*"|=>|\w+|[^\s]/g)]
    .filter(m => !m[0].startsWith("//") && !m[0].startsWith("/*"));
  const words = tokens.map(m => m[0]);
  let registry = false;
  for (let i = 0; i < words.length; i++) {
    if (words[i] === "fn") registry = words[i + 1]?.startsWith("has_") ?? false;
    if (registry || words[i] !== "match" || words[i + 2] !== "{") continue;
    let depth = 0;
    let names: number[] = [];
    let start = 0;
    function finish(end: number) {
      if (!names.length) return;
      const result = words.slice(start, end);
      if (constant(result)) for (const n of names) out.push({
        name: words[n].slice(1, -1), line: source.slice(0, tokens[n].index).split("\n").length,
        result: result.join(""),
      });
      names = [];
    }
    for (let j = i + 3; j < words.length; j++) {
      const t = words[j];
      if (!depth && t === "}") { finish(j); break; }
      if (!depth && (t.startsWith('"') || t === "_") && ["|", "=>"].includes(words[j + 1])) {
        finish(j);
        if (t === "_") break;
        names.push(j);
        while (words[j + 1] === "|" && words[j + 2]?.startsWith('"')) { j += 2; names.push(j); }
        start = j + 2;
      }
      if (["(", "[", "{"].includes(t)) depth++;
      if ([")", "]", "}"].includes(t)) depth--;
    }
  }
  return out;
}

export function newConstants(source: string, old: string): ConstantArm[] {
  const previous = new Set(constantArms(old).map(a => a.name + "=" + a.result));
  return constantArms(source).filter(a => !previous.has(a.name + "=" + a.result));
}

export function checkThunks(root: string, add: (id: string, ok: boolean, detail: string) => void) {
  const dir = path.join(root, "blood-ark-bpvm");
  if (!existsSync(dir)) return;
  const files = readdirSync(dir).filter(f => /^thunks_.*\.blood$/.test(f) && !/_tests?\.blood$/.test(f));
  if (!files.length) return;
  const git = (...args: string[]) => spawnSync("git", ["-C", root, ...args], { encoding: "utf8" });
  const envBase = process.env.DOOR_BASE_SHA?.trim();
  let base = envBase && git("cat-file", "-e", `${envBase}^{commit}`).status === 0 ? envBase : "";
  if (!base) base = git("merge-base", "HEAD", "origin/main").stdout?.trim() ?? "";
  if (!base) base = git("rev-parse", "--verify", "-q", "refs/door/trunk").stdout?.trim() ?? "";
  const changed = new Set<string>();
  if (base) {
    const diff = git("diff", "--name-only", base, "--", ...files.map(f => "blood-ark-bpvm/" + f));
    if (diff.status === 0) {
      for (const line of diff.stdout.split(/\r?\n/)) if (line) changed.add(line.trim());
    } else {
      for (const f of files) changed.add("blood-ark-bpvm/" + f);
    }
  } else {
    for (const f of files) changed.add("blood-ark-bpvm/" + f);
  }
  for (const file of files) {
    const rel = "blood-ark-bpvm/" + file;
    const source = readFileSync(path.join(dir, file), "utf8");
    let added: ConstantArm[] = [];
    if (changed.has(rel)) {
      const prior = base ? git("show", base + ":" + rel) : undefined;
      added = newConstants(source, prior?.status === 0 ? prior.stdout : "");
    }
    const all = constantArms(source);
    const flagged = added.map(a => a.name + " at line " + a.line);
    add("constant-thunk:" + rel, !added.length,
      added.length ? "new constant or empty native answers for " + flagged.join(", ")
        : all.length + " existing constant names for review — " + all.map(a => a.name).join(", "));
  }
}
