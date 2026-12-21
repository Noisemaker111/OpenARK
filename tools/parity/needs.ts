// Which parity cases a change should run, and which ones main owes. Parity never blocks landing: the
// parity lint in `bun tools/check.ts` runs after a slice lands (door's `after`) and opens an issue.
//
//   bun tools/parity/needs.ts <changed file>...   prints {"run": [...], "mainOwes": [...]} as JSON
//
// `run`: cases with no current passing record whose covered files the branch changed: the branch's own
// job. `mainOwes`: cases with no current record that the branch did not touch: main's job (whoever
// changed it runs them), so every worker does not run the same 10-minute case at once on the box.
import { findCase } from "./cases.ts";
import { parityGate } from "./gate.ts";

export function parityNeeds(rerun: string[], changed: string[], coversOf: (id: string) => string[]): { run: string[]; mainOwes: string[] } {
  const touches = (id: string) => {
    let covers: string[];
    try {
      covers = coversOf(id);
    } catch {
      return false;
    }
    return changed.some((f) => covers.some((c) => f === c || f.startsWith(`${c.replace(/\/$/, "")}/`)));
  };
  const ids = [...new Set(rerun)];
  // stock-vs-stock covers the probe: a branch that changed the probe owns it.
  return { run: ids.filter(touches), mainOwes: ids.filter((id) => !touches(id)) };
}

if (import.meta.main) {
  const g = parityGate(true);
  console.log(JSON.stringify(parityNeeds(g.rerun, process.argv.slice(2), (id) => findCase(id).covers)));
}
