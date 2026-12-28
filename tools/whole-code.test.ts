import { expect, test } from "bun:test";
import { byFunction } from "./whole-code.ts";

test("a hit is named by the function its line is in", () => {
  const row = (name: string, address: string, line: number, lines: number) => ({ name, address, file: "src/A.c", line, lines, signature: "" });
  const found = byFunction(
    [{ file: "src/A.c", line: 4, text: "  x = 1;" }, { file: "src/A.c", line: 12, text: "x = 2;" }, { file: "src/A.c", line: 13, text: "x = 3;" }],
    [row("A::First", "140001000", 1, 10), row("A::Second", "140002000", 11, 5)],
  );
  expect([...found]).toEqual([["A::First  0x140001000", ["x = 1;"]], ["A::Second  0x140002000", ["x = 2;", "x = 3;"]]]);
});
