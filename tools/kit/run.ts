// run.ts — Canonical shared runner entry for OpenARK tools.
// The implementation stays at asa-render/lib/run.ts (not moved by the TS-twin dedupe wave:
// that file is outside the owned set and imported by many ASA tools). This kit module
// re-exports its exact API (exec/step/need/verify/waitFor/spawn/main/Failure/Aborted/...) so
// ASA and ASE tools share one import path: "../../tools/kit/run.ts".
export * from "../../asa-render/lib/run.ts";
