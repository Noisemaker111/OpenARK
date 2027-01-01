// Preserve the package's export indices alongside the independent screen reader's objects.
import { readFileSync } from "node:fs";
import { objectsOf } from "../truth-pack/screens.ts";
import { parseExportProperties, parsePackage } from "../tools/sim/uasset-props.ts";

const file = process.argv[2];
if (!file) throw new Error("a cooked widget package is required");
const data = readFileSync(file);
const pkg = parsePackage(data, file);
const exports = pkg.exports.map((e) => {
  try {
    return { index: e.index, outer: e.outerIndex, props: parseExportProperties(pkg, e) };
  } catch (error) {
    return { index: e.index, outer: e.outerIndex, error: String(error) };
  }
});
console.log(JSON.stringify({ screen: objectsOf(data), exports }));
