// hidden-launch.ts — Canonical shared hidden-desktop launcher (single implementation for ASA + ASE).
// Pure helpers/types live in hidden-launch-core.ts, the Bun FFI Win32 spawn path in
// hidden-launch-win32.ts, and the static visible-launch guard in hidden-launch-guard.ts.
// asa-render/lib/hidden-launch.ts and ark-render/tools/bench/hidden-launch.ts are thin re-export shims.
export * from "./hidden-launch-core.ts";
export * from "./hidden-launch-win32.ts";
export * from "./hidden-launch-guard.ts";
