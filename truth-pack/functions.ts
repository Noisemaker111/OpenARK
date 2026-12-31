// Whether our client's functions give what ARK's own gave for the same input. The questions and ARK's answers are the files of
// `client-answers/answers/`. The client is asked with ARK's answers blanked out, and what it says is compared here.
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { Feature } from "./score.ts";

type Sheet = { asks: string[]; answers: string[]; rows: { asked: string[]; ark: string[] }[] };

/** `# function <tab> its inputs <tab> its outputs`, and a line a question: `function <tab> about <tab> inputs <tab> outputs`. */
export function sheetsOf(files: Record<string, string>): Map<string, Sheet> {
  const all = new Map<string, Sheet>();
  for (const [file, text] of Object.entries(files)) {
    for (const line of text.split("\n")) {
      const [name, a, b, c] = line.split("\t") as [string, string, string, string];
      if (line.startsWith("# ")) {
        if (all.has(name.slice(2))) throw new Error(`${name.slice(2)} is asked in two files, ${file} is one`);
        all.set(name.slice(2), { asks: a.split(" "), answers: b.split(" "), rows: [] });
      } else if (line && !line.startsWith("%")) {
        const sheet = all.get(name);
        if (!sheet || c === undefined || c.split(" ").length !== sheet.answers.length) throw new Error(`${file} has a line of no function: ${line.slice(0, 80)}`);
        sheet.rows.push({ asked: b.split(" "), ark: c.split(" ") });
      }
    }
  }
  return all;
}

/** The same files with every answer of ARK's gone. */
export const blanked = (text: string): string =>
  text.split("\n").map((line) => {
    const cells = line.split("\t");
    if (line.startsWith("#") || line.startsWith("%") || cells.length !== 4) return line;
    return [...cells.slice(0, 3), cells[3]!.split(" ").map((c) => (c.length === 8 ? "00000000" : "0")).join(" ")].join("\t");
  }).join("\n");

const bits = new DataView(new ArrayBuffer(4));
/** A float's 32 bits, or a whole number when it is not eight digits long. */
export function numberOf(cell: string): number {
  if (cell.length !== 8) return Number(cell);
  bits.setUint32(0, Number.parseInt(cell, 16));
  return bits.getFloat32(0);
}

/** Run the judge from this checkout once for both old and new client outputs, never the candidate binary.
 * Only differing, complete native rows need decoding. Keep missing rows and non-native columns strict. */
function compareTraces(pairs: string[]): string {
  if (!pairs.length) return "";
  const dir = mkdtempSync(join(tmpdir(), "native-check-"));
  try {
    const input = join(dir, "pairs"), output = join(dir, "verdicts");
    writeFileSync(input, pairs.join("\n"));
    const run = Bun.spawnSync(["blood", "run", "blood-ark-client/compare-cli", "--", input, output], { cwd: join(import.meta.dir, "..") });
    if (run.exitCode !== 0) throw new Error(`native judge failed: ${run.stderr.toString()}`);
    const verdicts = readFileSync(output, "utf8");
    if (verdicts.length !== pairs.length || /[^01]/.test(verdicts)) throw new Error("invalid native verdicts");
    return verdicts;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

/** One feature a function. `ours` has a line a question that something of ours answers: `function <tab> numbers`. */
export function functionFeatures(ours: string, files: Record<string, string>): Feature[] {
  const said = new Map<string, number[][]>();
  for (const line of ours.split("\n").filter(Boolean)) {
    const [name, numbers] = line.split("\t") as [string, string];
    (said.get(name) ?? said.set(name, []).get(name)!).push((numbers ?? "").split(" ").map(Number));
  }
  const sheets = sheetsOf(files);
  const pairs: string[] = [], indexes = new Map<string[], number>();
  for (const [name, { asks, rows }] of sheets) {
    if (asks[0] !== "frame...") continue;
    const mine = said.get(name);
    if (!mine || mine.length !== rows.length) continue;
    rows.forEach(({ ark }, k) => {
      const have = mine[k]!;
      if (have.length < ark.length || !have.every(Number.isSafeInteger)) return;
      if (have.length === ark.length && ark.every((v, i) => Number(v) === have[i])) return;
      indexes.set(ark, pairs.length);
      pairs.push(ark.join(" ") + "\t" + have.join(" "));
    });
  }
  const effects = compareTraces(pairs);
  return [...sheets].map(([name, { asks, answers, rows }]) => {
    const mine = said.get(name) ?? [];
    const off = rows.flatMap(({ asked, ark }, k) => {
      if (asks[0] === "frame...") {
        const have = mine[k];
        if (!have) return [`question ${k + 1}: no frame`];
        const index = indexes.get(ark);
        if (index !== undefined ? effects[index] === "1" : have.length === ark.length && ark.every((v, i) => Number(v) === have[i])) return [];
        return [`question ${k + 1}: native answer differs`];
      }
      // After a last name `keys...` come the bytes it reads, which are no sizes to round by.
      const sizes = (asks.at(-1)!.endsWith("...") ? asked.slice(0, asks.length - 1) : asked).map(numberOf);
      const largest = Math.max(0, ...sizes.map(Math.abs).filter(Number.isFinite));
      const wrong = answers.filter((_, i) => {
        const [want, have] = [numberOf(ark[i]!), mine[k]?.[i]];
        if (have === undefined) return true;
        // The same sum in another order differs by a millionth; a yes, a no and a whole number are the same or they are not.
        return !(want === have || (Number.isNaN(want) && Number.isNaN(have)) || (ark[i]!.length === 8 && Math.abs(want - have) <= Math.max(largest, Math.abs(want)) * 1e-6));
      });
      return wrong.length ? [`question ${k + 1}: ${wrong.join(" ")} ${mine[k]?.join(" ") ?? "nothing"}, not ${ark.map(numberOf).join(" ")}`] : [];
    });
    return {
      id: `functions.${name}`, family: "functions", pass: rows.length > 0 && mine.length === rows.length && off.length === 0,
      ours: mine.length === 0 ? "nothing of ours answers it" : off.length ? `${rows.length - off.length} of ${rows.length} answers: ${off.slice(0, 3).join("; ")}`.slice(0, 600) : `${mine.length} answers`,
      stock: `${rows.length} answers`,
    };
  });
}
