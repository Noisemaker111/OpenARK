import { expect, test } from "bun:test";
import { lastJudged } from "./queue-needs.ts";

test("a score of the client alone hides nothing the server took before it", () => {
  const kept: Record<string, { commit: string; passed?: string[] }> = { c: { commit: "client" }, b: { commit: "server", passed: ["answers x"] }, a: { commit: "older", passed: ["answers x"] } };
  expect(lastJudged(["c", "b", "a"], (at) => kept[at]!)).toBe("server");
  expect(() => lastJudged(["c"], (at) => kept[at]!)).toThrow();
});
