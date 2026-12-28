// The gate's own rollout plan (`ark promote all --dry-run --json`), as `vps live` reads it.
export interface PromotePlanJson {
  changes: { kind: string; hash: string; maps: string[]; blocked: boolean; passed: boolean }[];
  canaries: string[];
  in_place: string[];
  handover: string[];
  current: string[];
  /** An empty map (maybe outside --maps) already running these artifacts: the proven canary. */
  proven_by?: string | null;
  refusals: string[];
}

export function parsePromotePlan(out: string): PromotePlanJson | null {
  const line = out.split("\n").reverse().find((l) => l.trim().startsWith("{"));
  if (!line) return null;
  try {
    return JSON.parse(line) as PromotePlanJson;
  } catch {
    return null;
  }
}

export function stagingNeeds(p: PromotePlanJson): { stage: string[]; blocked: string[] } {
  const changing = p.changes.filter((c) => c.maps.length > 0);
  return {
    stage: changing.filter((c) => !c.passed && !c.blocked).map((c) => c.kind),
    blocked: changing.filter((c) => c.blocked).map((c) => `${c.kind} ${c.hash.slice(0, 12)}`),
  };
}
