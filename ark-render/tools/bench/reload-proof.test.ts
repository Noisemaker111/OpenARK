// Offline tests for tools/bench/reload-proof.ts: the bench script parses as the payload reads it, and the
// summary counts what the payload and server logged.
import { describe, expect, test } from "bun:test";
import { benchScript, summarize } from "./reload-proof.ts";

describe("reload-proof", () => {
  test("bench script runs crossbow (kiting) then longneck rounds and quits", () => {
    const s = benchScript(10).split("\n");
    expect(s[0]).toBe("spawn");
    expect(s).toContain("shoot-reload 10 500 0.08 0.02 Sauropod kite");
    expect(s).toContain("shoot-reload 10 500 0.08 0.02 Sauropod");
    expect(s.filter((l) => l.startsWith("cmd cheat GiveItem")).length).toBe(4);
    expect(s.at(-2)).toBe("quit");
  });

  test("summary counts dead time, lost clicks and the server's held steps", () => {
    const ev = (o: object) => JSON.stringify({ t_ms: 1, tid: 1, ...o });
    const diag = [
      ev({ kind: "reload_prediction", msg: "on" }),
      ev({ kind: "reload", outcome: "Ready", dead_ms: 0, fire_lost: 0, restarts: 0, predicted: true }),
      ev({ kind: "reload", outcome: "Ready", dead_ms: 180, fire_lost: 2, restarts: 1, predicted: false }),
      ev({ kind: "reload", outcome: "Stuck", dead_ms: 9000, fire_lost: 0, restarts: 0, predicted: false }),
      ev({ kind: "reload_overruled" }),
      "not json",
    ].join("\n");
    const results = "result name=shoot_reload weapon=WeapCrossbow_C kite=true rounds=25 stuck=0 hard_stuck=0\nother line";
    const s = summarize("150,30", diag, results, '{"fire_ok":40,"fire_late":3,"reload_dropped":0}');
    expect(s.prediction_on).toBe(true);
    expect(s.client).toMatchObject({ reloads: 3, ready: 2, dead: 1, dead_max_ms: 180, fire_lost: 2, restarts: 1, stuck: 1, predicted: 1, overruled: 1 });
    expect(s.bench[0]).toMatchObject({ weapon: "WeapCrossbow_C", stuck: "0" });
    expect(s.server).toMatchObject({ fire_late: 3 });
  });
});
