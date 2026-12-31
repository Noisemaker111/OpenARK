import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { blanked, functionFeatures, numberOf } from "./functions.ts";

const files = { "a.tsv": "# FMath::Half\tx\thalf small\n% FMath::Half\t1\t1\nFMath::Half\t\t40000000\t3f800000 1\nFMath::Half\t\t7fc00000\t7fc00000 0\n" };
const pass = (ours: string) => functionFeatures(ours, files).map((f) => f.pass);
const answers = (file: string) => readFileSync(join(import.meta.dir, "../client-answers/answers", file), "utf8");

test("the client is asked without ARK's answers", () => {
  expect(blanked(files["a.tsv"])).toBe(files["a.tsv"].replace("3f800000 1", "00000000 0").replace("7fc00000 0", "00000000 0"));
  expect(numberOf("3f800000")).toBe(1);
});

test("numbers decode by documented producer format, not by cell length", () => {
  expect(numberOf("3f800000")).toBe(1);
  expect(numberOf("0.746945")).toBe(0.746945);
  expect(numberOf("10678309")).toBe(10678309);
  expect(numberOf("40000000")).toBe(40000000);
  expect(numberOf("40000000", true)).toBe(2);
  expect(numberOf("1.5e-05")).toBe(1.5e-5);
});

test("an all-digit hex float column keeps its bits, even with an empty zero row", () => {
  const sheet = { "x.tsv": "# A::B\tx\ty\nA::B\tsub\t0\t40000000\nA::B\tsub\t0\t0\n" };
  expect(functionFeatures("A::B\t2\nA::B\t0\n", sheet)[0]!.pass).toBe(true);
  expect(functionFeatures("A::B\t40000000\nA::B\t0\n", sheet)[0]!.pass).toBe(false);
});

test("blanking keeps zero bits in a hex float column and decimal zero elsewhere", () => {
  const text = "# A::B\tx\tdecimal integer bits\nA::B\tsub\t0\t0.746945 10678309 40000000\nA::B\tsub\t0\t1 2 3f800000\n";
  expect(blanked(text)).toBe("# A::B\tx\tdecimal integer bits\nA::B\tsub\t0\t0 0 00000000\nA::B\tsub\t0\t0 0 00000000\n");
});

test("only every answer the same is a match: a yes or no exactly, a sum to a millionth", () => {
  expect(pass("FMath::Half\t1.0000005 1\nFMath::Half\tNaN 0\n")).toEqual([true]);
  for (const wrong of ["", "FMath::Half\t1 1\n", "FMath::Half\t1.000003 1\nFMath::Half\tNaN 0\n", "FMath::Half\t1.001 1\nFMath::Half\tNaN 0\n", "FMath::Half\t1 0.9999999\nFMath::Half\tNaN 0\n", "FMath::Half\t1 1\nFMath::Half\t0 0\n", "FMath::Half\t1\nFMath::Half\tNaN\n", "FMath::Half\t1 1\nFMath::Half\tNaN 0\nFMath::Half\t1 1\n"]) expect(pass(wrong)).toEqual([false]);
});

test("real MovieScene answers decode decimal floats and keep six-digit tolerance", () => {
  const text = answers("movie_scenes.tsv");
  const rows = text.split("\n").filter((l) => l && !l.startsWith("#") && !l.startsWith("%"));
  expect(rows.some((l) => l.split("\t")[3]!.split(" ").includes("0.746945"))).toBe(true);
  const ours = rows.map((l) => {
    const c = l.split("\t");
    return `${c[0]}\t${c[3]}`;
  }).join("\n");
  expect(functionFeatures(ours, { "movie_scenes.tsv": text }).map((f) => f.pass)).toEqual([true, true, true]);
  const wrong = rows.map((l) => {
    const c = l.split("\t");
    const out = c[3]!.split(" ").map((v) => (v === "0.746945" ? "0" : v));
    return `${c[0]}\t${out.join(" ")}`;
  }).join("\n");
  expect(functionFeatures(wrong, { "movie_scenes.tsv": text }).map((f) => f.pass)).toEqual([false, true, true]);
  const one = { "movie_scenes.tsv": "# UMovieSceneColorSection::Eval\ttime a\tr\nUMovieSceneColorSection::Eval\tsub\t0.5\t0.746945\n" };
  const check = (out: string) => functionFeatures(`UMovieSceneColorSection::Eval\t${out}\n`, one)[0]!.pass;
  expect(check("0.746951")).toBe(true);
  expect(check("0.746965")).toBe(false);
});

test("real mesh answers keep float bits separate from whole numbers including left", () => {
  for (const [file, name, floats] of [
    ["skinned_meshes.tsv", "USkeletalMesh::Serialize", new Set([0, 1, 2, 3, 4, 5, 6])],
    ["meshes.tsv", "UStaticMesh::Serialize", new Set([16, 17, 18, 19, 20, 21, 22, 27])],
    ["meshes.tsv", "FStaticMeshLODResources::Serialize", new Set([16, 17, 18, 19, 20, 21, 22, 27])],
  ] as const) {
    const text = answers(file);
    const headings = new Set<string>(), rows: string[][] = [];
    for (const line of text.split("\n")) {
      if (line.startsWith("# ")) headings.add(line.slice(2).split("\t")[0]!);
      else if (line && !line.startsWith("%") && headings.has(line.split("\t")[0]!)) rows.push(line.split("\t"));
    }
    const selected = rows.filter((r) => r[0] === name);
    const sheet = text.split("\n").filter((l) => l.startsWith("# ") && l.slice(2).startsWith(`${name}\t`)).concat(selected.map((r) => r.join("\t")), ["% "+name+"\t1\t1"]).join("\n");
    const ours = selected.map((r) => `${name}\t${r[3]!.split(" ").map((c, i) => numberOf(c, floats.has(i))).join(" ")}`).join("\n");
    expect(functionFeatures(ours, { [file]: sheet })[0]!.pass).toBe(true);
    if (name === "USkeletalMesh::Serialize") {
      expect(selected.some((r) => r[3]!.split(" ").includes("10678309"))).toBe(true);
      const bumped = selected.slice();
      const victim = bumped.findIndex((r) => r[3]!.split(" ").includes("10678309"));
      const cells = bumped[victim]!.slice();
      const outputs = cells[3]!.split(" ");
      outputs[49] = String(Number(outputs[49]) + 1);
      cells[3] = outputs.join(" ");
      bumped[victim] = cells;
      const wrong = bumped.map((r) => `${name}\t${r[3]!.split(" ").map((c, i) => numberOf(c, floats.has(i))).join(" ")}`).join("\n");
      expect(functionFeatures(wrong, { [file]: sheet })[0]!.pass).toBe(false);
    }
  }
}, 30_000);

test("a missing, partial or fractional native frame cannot match a complete answer", () => {
  const sheet = { "native.tsv": "# Actor::Flag\tframe...\teffect#1 effect#2\nActor::Flag\t0\t1 45\t1 84\n" };
  const check = (text: string) => functionFeatures(text, sheet)[0]!.pass;
  expect(check("Actor::Flag\t1 84\n")).toBe(true);
  for (const wrong of ["", "Actor::Flag\t1\n", "Actor::Flag\t1 84.1\n", "Actor::Flag\t1 84\nActor::Flag\t1 84\n"]) {
    expect(check(wrong)).toBe(false);
  }
});
