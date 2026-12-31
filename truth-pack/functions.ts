// Whether our client's functions give what ARK's own gave for the same input. The questions and ARK's answers are the files of
// `client-answers/answers/`. The client is asked with ARK's answers blanked out, and what it says is compared here.
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { Feature } from "./score.ts";

type Sheet = { asks: string[]; answers: string[]; rows: { asked: string[]; ark: string[] }[] };

const MOVIE_SCENE_FUNCTIONS = new Set([
  "UMovieSceneColorSection::Eval",
  "FMovieScene2DTransformTrackInstance::Update",
  "FMovieSceneMarginTrackInstance::Update",
]);

const HEX_WORD = /^[0-9a-f]{8}$/;
const DECIMAL_NUMBER = /^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$/;
const bits = new DataView(new ArrayBuffer(4));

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

const isHexWord = (cell: string): boolean => HEX_WORD.test(cell);

/** Unambiguously 8 hex digits of a float: has `a`..`f`, a leading `'0'`, or `-0.0` (`80000000`).
 * An all-digit word such as `10678309` is a whole number unless its column is known to hold float bits. */
const isHexFloat = (cell: string): boolean => {
  if (!isHexWord(cell)) return false;
  if (cell[0] === "0" || cell === "80000000") return true;
  for (let i = 0; i < 8; i++) {
    const c = cell.charCodeAt(i);
    if (c >= 97 && c <= 102) return true;
  }
  return false;
};

const hexFloat = (cell: string): number => {
  bits.setUint32(0, Number.parseInt(cell, 16));
  return bits.getFloat32(0);
};

type Decoded = { value: number; float: "hex" | "decimal" | undefined };

/** One cell by the format its producer documented: look at the column, not the cell's length.
 * `msDec` is set for the MovieScene questions, which write 6-significant-digit decimal strings for every number. */
function decodeNumber(cell: string, inHexColumn: boolean, msDec: boolean): Decoded | undefined {
  if (!cell) return undefined;
  if (!msDec && (isHexFloat(cell) || (inHexColumn && isHexWord(cell)))) return { value: hexFloat(cell), float: "hex" };
  if (!DECIMAL_NUMBER.test(cell)) return undefined;
  return { value: Number(cell), float: msDec || /[.eE]/.test(cell) ? "decimal" : undefined };
}

type HexStats = { hasHex: boolean[]; hasRaw: boolean[]; allRaw: boolean[]; onlyRawOrZero: boolean[]; seen: boolean[] };

function noteHexCell(s: HexStats, k: number, cell: string): void {
  while (s.hasHex.length <= k) { s.hasHex.push(false); s.hasRaw.push(false); s.allRaw.push(true); s.onlyRawOrZero.push(true); s.seen.push(false); }
  if (!cell) return;
  s.hasRaw[k] = s.hasRaw[k]! || isHexWord(cell);
  s.seen[k] = true;
  if (isHexFloat(cell)) s.hasHex[k] = true;
  if (!isHexWord(cell)) {
    s.allRaw[k] = false;
    if (cell !== "0") s.onlyRawOrZero[k] = false;
  }
}

function finishHexColumns(s: HexStats, variadicFrom: number): boolean[] {
  const out = s.hasHex.map((has, k) =>
    has || (s.seen[k]! && s.allRaw[k]!) || (s.hasRaw[k]! && s.onlyRawOrZero[k]!));
  if (variadicFrom < out.length) {
    let anyHex = false, allVariadicRaw = true, anySeen = false;
    for (let k = variadicFrom; k < out.length; k++) {
      if (s.hasHex[k]) anyHex = true;
      if (s.seen[k]) {
        anySeen = true;
        if (!s.allRaw[k]) allVariadicRaw = false;
      }
    }
    if (anyHex || (anySeen && allVariadicRaw)) for (let k = variadicFrom; k < out.length; k++) out[k] = true;
  }
  return out;
}

/** Columns whose cells the producer wrote as 8 hex digits of a 32-bit float, when a column's all-digit words
 * alone cannot say whether they are float bits or whole numbers. A float column's empty-screen zero row (`0`)
 * does not make its other rows whole numbers. Variadic columns share one logical stream. */
function detectHexColumns(rows: string[][], variadicFrom: number): boolean[] {
  const s: HexStats = { hasHex: [], hasRaw: [], allRaw: [], onlyRawOrZero: [], seen: [] };
  for (const cells of rows) for (let k = 0; k < cells.length; k++) noteHexCell(s, k, cells[k]!);
  return finishHexColumns(s, variadicFrom);
}

/** The same files with every answer of ARK's gone. A float bit pattern becomes zero bits; a decimal or whole number becomes `0`. */
export const blanked = (text: string): string => {
  const lines = text.split("\n");
  const headers = new Map<string, { frame: boolean; variadicFrom: number }>();
  for (const line of lines) {
    if (!line.startsWith("# ")) continue;
    const [name, asks, answers] = line.slice(2).split("\t") as [string, string, string];
    if (!name || answers === undefined) continue;
    const at = answers.split(" ").findIndex((c) => c.includes("#"));
    headers.set(name, { frame: asks === "frame...", variadicFrom: at < 0 ? Number.POSITIVE_INFINITY : at });
  }
  const stats = new Map<string, HexStats>();
  const needsStats = [...headers.values()].some((h) => !h.frame);
  if (needsStats) {
    for (const line of lines) {
      if (!line || line.startsWith("#") || line.startsWith("%")) continue;
      const tab = line.indexOf("\t");
      if (tab < 0) continue;
      const header = headers.get(line.slice(0, tab));
      if (!header || header.frame) continue;
      const cells = line.split("\t");
      if (cells.length !== 4) continue;
      let s = stats.get(cells[0]!);
      if (!s) stats.set(cells[0]!, s = { hasHex: [], hasRaw: [], allRaw: [], onlyRawOrZero: [], seen: [] });
      const outputs = cells[3]!.split(" ");
      for (let k = 0; k < outputs.length; k++) noteHexCell(s, k, outputs[k]!);
    }
  }
  const hexColumns = new Map<string, boolean[]>();
  for (const [name, header] of headers) {
    if (header.frame) continue;
    const s = stats.get(name);
    hexColumns.set(name, s ? finishHexColumns(s, header.variadicFrom) : []);
  }
  return lines.map((line) => {
    const cells = line.split("\t");
    if (line.startsWith("#") || line.startsWith("%") || cells.length !== 4) return line;
    const header = headers.get(cells[0]!);
    const hex = hexColumns.get(cells[0]!) ?? [];
    return [...cells.slice(0, 3), cells[3]!.split(" ").map((c, k) =>
      !header?.frame && (isHexFloat(c) || (hex[k] && isHexWord(c))) ? "00000000" : "0").join(" ")].join("\t");
  }).join("\n");
};

/** A cell as a number: a float's 32 bits when unambiguous (or when its column is known to hold float bits),
 * `msDec` for a MovieScene decimal string, otherwise a decimal float or whole number. */
export function numberOf(cell: string, inHexColumn = false, msDec = false): number {
  return decodeNumber(cell, inHexColumn, msDec)?.value ?? Number.NaN;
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
    const msDec = MOVIE_SCENE_FUNCTIONS.has(name);
    const inVariadic = asks.at(-1)!.endsWith("...") ? asks.length - 1 : Number.POSITIVE_INFINITY;
    const outVariadic = answers.findIndex((a) => a.includes("#"));
    const inHex = msDec ? [] : detectHexColumns(rows.map((r) => r.asked), inVariadic);
    const outHex = msDec ? [] : detectHexColumns(rows.map((r) => r.ark), outVariadic < 0 ? Number.POSITIVE_INFINITY : outVariadic);
    const off = rows.flatMap(({ asked, ark }, k) => {
      if (asks[0] === "frame...") {
        const have = mine[k];
        if (!have) return [`question ${k + 1}: no frame`];
        const index = indexes.get(ark);
        if (index !== undefined ? effects[index] === "1" : have.length === ark.length && ark.every((v, i) => Number(v) === have[i])) return [];
        return [`question ${k + 1}: native answer differs`];
      }
      // After a last name `keys...` come the bytes it reads, which are no sizes to round by.
      const sizes = (asks.at(-1)!.endsWith("...") ? asked.slice(0, asks.length - 1) : asked)
        .map((c, i) => decodeNumber(c, inHex[i] ?? false, msDec)?.value ?? Number.NaN);
      const largest = Math.max(0, ...sizes.map(Math.abs).filter(Number.isFinite));
      const wrong = answers.filter((_, i) => {
        const [want, have] = [decodeNumber(ark[i]!, outHex[i] ?? false, msDec), mine[k]?.[i]];
        if (!want || have === undefined) return true;
        // The same sum in another order differs by a millionth; MovieScene's six digits need a hundred-thousandth.
        // A yes, a no and a whole number are the same or they are not.
        if (want.value === have || (Number.isNaN(want.value) && Number.isNaN(have))) return false;
        if (!want.float || !Number.isFinite(want.value) || !Number.isFinite(have)) return true;
        const tolerance = want.float === "decimal" ? 1e-5 : 1e-6;
        return !(Math.abs(want.value - have) <= Math.max(largest, Math.abs(want.value)) * tolerance);
      });
      return wrong.length ? [`question ${k + 1}: ${wrong.join(" ")} ${mine[k]?.join(" ") ?? "nothing"}, not ${ark.map((c, i) => decodeNumber(c, outHex[i] ?? false, msDec)?.value ?? Number.NaN).join(" ")}`] : [];
    });
    return {
      id: `functions.${name}`, family: "functions", pass: rows.length > 0 && mine.length === rows.length && off.length === 0,
      ours: mine.length === 0 ? "nothing of ours answers it" : off.length ? `${rows.length - off.length} of ${rows.length} answers: ${off.slice(0, 3).join("; ")}`.slice(0, 600) : `${mine.length} answers`,
      stock: `${rows.length} answers`,
    };
  });
}
