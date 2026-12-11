// Keeps every screen on the shared controls and colour tokens (src/components/ui.tsx, src/index.css).
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";

const root = join(import.meta.dir, "..", "src");
const files: string[] = [];
const walk = (d: string) => {
  for (const f of readdirSync(d)) {
    const p = join(d, f);
    if (statSync(p).isDirectory()) walk(p);
    else if (p.endsWith(".tsx")) files.push(p);
  }
};
walk(root);

const RULES: Array<{ re: RegExp; msg: string; except?: string[] }> = [
  { re: /(?<!fill=")#[0-9a-fA-F]{6}\b/, msg: "hard-coded colour: use a token from src/index.css (bg-surface, text-muted, border-line…)" },
  { re: /type="range"/, msg: "native range input: use <Slider> from src/components/ui.tsx", except: ["components/ui.tsx"] },
  { re: /type="checkbox"/, msg: "checkbox: use <Switch> from src/components/ui.tsx" },
  { re: /animate-ping|animate-pulse/, msg: "pulsing status dot: show state as text, and changes as a toast (src/lib/notify.ts)" },
  { re: /\bcyan-\d00\b/, msg: "raw cyan: the one accent is the `accent` token, used sparingly" },
];

let bad = 0;
for (const f of files) {
  const rel = relative(root, f).replaceAll("\\", "/");
  readFileSync(f, "utf8")
    .split("\n")
    .forEach((line, i) => {
      for (const r of RULES) {
        if (r.except?.includes(rel)) continue;
        if (r.re.test(line)) {
          console.error(`src/${rel}:${i + 1}: ${r.msg}`);
          bad++;
        }
      }
    });
}
if (bad) process.exit(1);
console.log(`ui check: ${files.length} files ok`);
