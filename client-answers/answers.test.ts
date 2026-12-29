// The client judge reads every answers file here, and refuses all of them for one line it cannot read.
import { expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { blanked, sheetsOf } from "../truth-pack/functions.ts";

const folder = join(import.meta.dir, "answers");
const files = Object.fromEntries(readdirSync(folder).filter((f) => f.endsWith(".tsv")).map((f) => [f, readFileSync(join(folder, f), "utf8")]));

test("the client judge can read every answer ARK gave", () => {
  const sheets = sheetsOf(files);
  expect([...sheets].filter(([, s]) => s.rows.length === 0).map(([name]) => name)).toEqual([]);
  for (const text of Object.values(files)) expect(() => sheetsOf({ blanked: blanked(text) })).not.toThrow();
}, 30_000);
