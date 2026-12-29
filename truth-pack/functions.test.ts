import { expect, test } from "bun:test";
import { blanked, functionFeatures, numberOf } from "./functions.ts";

const files = { "a.tsv": "# FMath::Half\tx\thalf small\n% FMath::Half\t1\t1\nFMath::Half\t\t40000000\t3f800000 1\nFMath::Half\t\t7fc00000\t7fc00000 0\n" };
const pass = (ours: string) => functionFeatures(ours, files).map((f) => f.pass);

test("the client is asked without ARK's answers", () => {
  expect(blanked(files["a.tsv"])).toBe(files["a.tsv"].replace("3f800000 1", "00000000 0").replace("7fc00000 0", "00000000 0"));
  expect(numberOf("3f800000")).toBe(1);
});

test("only every answer the same is a match: a yes or no exactly, a sum to a millionth", () => {
  expect(pass("FMath::Half\t1.0000005 1\nFMath::Half\tNaN 0\n")).toEqual([true]);
  for (const wrong of ["", "FMath::Half\t1 1\n", "FMath::Half\t1.001 1\nFMath::Half\tNaN 0\n", "FMath::Half\t1 0.9999999\nFMath::Half\tNaN 0\n", "FMath::Half\t1 1\nFMath::Half\t0 0\n", "FMath::Half\t1\nFMath::Half\tNaN\n", "FMath::Half\t1 1\nFMath::Half\tNaN 0\nFMath::Half\t1 1\n"]) expect(pass(wrong)).toEqual([false]);
});

test("a missing, partial or fractional native frame cannot match a complete answer", () => {
  const sheet = { "native.tsv": "# Actor::Flag\tframe...\teffect#1 effect#2\nActor::Flag\t0\t1 45\t1 84\n" };
  const check = (text: string) => functionFeatures(text, sheet)[0]!.pass;
  expect(check("Actor::Flag\t1 84\n")).toBe(true);
  for (const wrong of ["", "Actor::Flag\t1\n", "Actor::Flag\t1 84.1\n", "Actor::Flag\t1 84\nActor::Flag\t1 84\n"]) {
    expect(check(wrong)).toBe(false);
  }
});
