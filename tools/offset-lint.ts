// offset-lint.ts — no new `actor + 0x90` in feature code.
//
// Field offsets are game truth: they live once, named, in games/evolved/ark-server-abi (offsets.rs,
// reflect.rs) or the generated PDB map, and feature code reads `ACTOR_ROOT_COMPONENT` instead of
// rediscovering 0x90 by poking memory. This lint checks only the lines the branch adds against
// origin/main's merge base, so it needs no baseline file and old code is fixed as it is touched.
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import path from "node:path";

export interface AddedLine {
  file: string;
  line: number;
  text: string;
}

export const OFFSET_FIX =
  "name the field once in games/evolved/ark-server-abi (offsets.rs / reflect.rs, or the generated PDB map) and use that constant or reflect lookup here";

const SCOPED_ROOTS = ["ark-render/crates/", "installer/", "tools/"];

/** Feature code the lint covers: .rs/.ts under the scoped roots, minus tests and generated code. */
export function offsetLintScoped(file: string): boolean {
  const f = file.replace(/\\/g, "/");
  if (!/\.(rs|ts|tsx)$/.test(f)) return false;
  if (!SCOPED_ROOTS.some((r) => f.startsWith(r))) return false;
  if (/(^|\/)(tests?|generated|fixtures?)\//.test(f)) return false;
  const base = f.split("/").at(-1) ?? f;
  return !(base.includes(".test.") || base.startsWith("test") || base.endsWith("_test.rs") || base === "tests.rs");
}

// A pointer-ish name (actor, obj, base, ptr, addr, pawn, ...) then `+ 0x..`, `.add(0x..)`,
// `.wrapping_add(0x..)`, `.byte_add(0x..)` or `.offset(0x..)`.
const PTR_NAME = String.raw`\b[A-Za-z_]*(?:ptr|addr|address|base|actor|obj|object|this|pawn|controller|comp|component|world|inst|instance|cdo|class|struct|vtable|vt|self_|pc|gm|state)[A-Za-z0-9_]*\b\)?`;
const OFFSET_OP = String.raw`\s*(?:\+\s*|\.(?:wrapping_add|byte_add|add|offset|byte_offset)\(\s*)0x[0-9a-fA-F]+`;
const PTR_OFFSET = new RegExp(PTR_NAME + OFFSET_OP, "i");
// Any `(x + 0x..) as *const|*mut` / `x + 0x.. as *const`, whatever the variable is called.
const CAST_AFTER_OFFSET = /\+\s*0x[0-9a-fA-F]+\s*\)?\s*as\s+\*(?:const|mut)\b/;

/** Added lines that do raw offset arithmetic on a game pointer. */
export function findOffsetArithmetic(lines: AddedLine[]): AddedLine[] {
  return lines.filter((l) => {
    if (!offsetLintScoped(l.file)) return false;
    const t = l.text.trim();
    if (!t || t.startsWith("//") || t.startsWith("*") || t.startsWith("/*") || t.startsWith("#")) return false;
    const code = t.replace(/\/\/.*$/, "");
    if (/^(?:pub(?:\([^)]*\))?\s+)?(?:const|static)\s+[A-Z][A-Z0-9_]*\s*:/.test(code)) return false;
    return PTR_OFFSET.test(code) || CAST_AFTER_OFFSET.test(code);
  });
}

/** Parse `git diff -U0` output into the added lines with their new-file line numbers.
 *  A line the same diff deletes elsewhere was moved, not written: splitting a file must
 *  not turn its old code into new violations (16 false hits after splitting ram/mod.rs). */
export function parseAddedLines(diff: string): AddedLine[] {
  const out: AddedLine[] = [];
  const removed = new Map<string, number>();
  let file = "";
  let next = 0;
  for (const raw of diff.split("\n")) {
    const line = raw.replace(/\r$/, "");
    if (line.startsWith("+++ ")) {
      file = line.startsWith("+++ b/") ? line.slice(6) : "";
      continue;
    }
    if (line.startsWith("--- ")) continue;
    const hunk = /^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(line);
    if (hunk) {
      next = Number(hunk[1]);
      continue;
    }
    if (line.startsWith("-")) {
      const t = line.slice(1).trim();
      removed.set(t, (removed.get(t) ?? 0) + 1);
      continue;
    }
    if (!file) continue;
    if (line.startsWith("+")) out.push({ file, line: next++, text: line.slice(1) });
    else if (line.startsWith(" ")) next++;
  }
  return out.filter((l) => {
    const t = l.text.trim();
    const n = removed.get(t) ?? 0;
    if (!n) return true;
    removed.set(t, n - 1);
    return false;
  });
}

/** Lines this checkout (commits + working tree) adds since its merge base with origin/main; [] without git or the ref. */
export function addedLinesVsMain(root: string): AddedLine[] {
  if (!existsSync(path.join(root, ".git"))) return [];
  const base = spawnSync("git", ["-C", root, "merge-base", "HEAD", "origin/main"], { encoding: "utf8" });
  if (base.status !== 0 || !base.stdout.trim()) return [];
  const diff = spawnSync("git", ["-C", root, "diff", "-U0", "--no-color", "--no-ext-diff", base.stdout.trim(), "--", ...SCOPED_ROOTS], {
    encoding: "utf8",
    maxBuffer: 256 * 1024 * 1024,
  });
  return diff.status === 0 ? parseAddedLines(diff.stdout) : [];
}
