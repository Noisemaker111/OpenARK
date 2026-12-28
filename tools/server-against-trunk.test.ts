import { expect, test } from "bun:test";
import { against } from "./server-against-trunk.ts";

test("a feature trunk matched and this server does not is lost, and the other way round gained", () => {
  const mine = { matched: 2, total: 3, features: [{ id: "a", pass: true }, { id: "b", pass: false }, { id: "c", pass: true }] };
  expect(against(mine, { commit: "0123456789ab", matched: 2, total: 3, passed: ["a", "b"] })).toBe("against trunk at 012345678 (2 of 3): 1 gained, 1 lost\n  LOST b\n  gained c");
});
