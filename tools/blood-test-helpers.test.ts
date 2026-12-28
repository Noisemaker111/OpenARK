// `blood test` compiles `*_tests.blood` in and `blood build` does not: a server file that calls a
// helper only they define passes every test and leaves the server unbuildable (#640, fixed by #646).
import { expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const server = fileURLToPath(new URL("../blood-ark-server/", import.meta.url));
const code = (file: string) =>
  readFileSync(path.join(server, file), "utf8").replace(/"(?:\\.|[^"\\\n])*"|\/\/.*$/gm, '""');

/** Free functions `tests` defines and `shipped` calls, with no definition of its own in `shipped`. */
export function testOnlyCalls(shipped: Map<string, string>, tests: string[]): string[] {
  const defined = (text: string) => [...text.matchAll(/^(?:pub )?fn (\w+)/gm)].map((m) => m[1]!);
  const own = new Set([...shipped.values()].flatMap(defined));
  const helpers = new Set(tests.flatMap(defined).filter((name) => !own.has(name)));
  const found: string[] = [];
  for (const [file, text] of shipped) {
    for (const m of text.matchAll(/(?<![.\w])(\w+)\s*\(/g)) {
      if (helpers.has(m[1]!)) found.push(`${file}: ${m[1]}`);
    }
  }
  return found;
}

test("the server calls nothing only its test files define", () => {
  const files = readdirSync(server, { withFileTypes: true }).filter((f) => f.isFile() && f.name.endsWith(".blood")).map((f) => f.name);
  const shipped = new Map(files.filter((f) => !f.endsWith("_tests.blood")).map((f) => [f, code(f)]));
  const tests = files.filter((f) => f.endsWith("_tests.blood")).map(code);
  expect(testOnlyCalls(shipped, tests)).toEqual([]);
});

test("a helper from a test file is caught", () => {
  expect(testOnlyCalls(new Map([["a.blood", 'test "x" { let s = helper(1) }']]), ["fn helper(n: u32) {}"])).toEqual(["a.blood: helper"]);
});
