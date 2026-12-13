// release-version.ts — TS mirror of the one-version encoder in
// helpers/ark-contracts/src/release.rs (`version_code` / `version_label` / `version_decode`).
// One release number everywhere: app tag vX.Y.Z = site = GitHub release = signed payload
// manifest `version`. code = X*1_000_000 + Y*1_000 + Z (minor/patch < 1000), so
// v0.1.1 -> 1001, which sorts above the legacy payload-v17 code (17).
// Agreement vectors live in release-version.test.ts and the Rust tests; keep both in step.

export function versionCode(tag: string): number {
  const m = /^v?(\d+)\.(\d+)\.(\d+)$/.exec(tag.trim());
  if (!m) throw new Error(`release tag must be vX.Y.Z (got '${tag}')`);
  const [x, y, z] = [Number(m[1]), Number(m[2]), Number(m[3])];
  if (y >= 1000 || z >= 1000) {
    throw new Error(`release tag minor/patch must be < 1000 for versionCode (got '${tag}')`);
  }
  const code = x * 1_000_000 + y * 1_000 + z;
  if (!Number.isSafeInteger(code)) {
    throw new Error(`release tag '${tag}' overflows the version code`);
  }
  return code;
}

export function versionDecode(code: number): { major: number; minor: number; patch: number } {
  if (!Number.isSafeInteger(code) || code < 0) {
    throw new Error(`version code must be a non-negative integer (got ${code})`);
  }
  return { major: Math.floor(code / 1_000_000), minor: Math.floor(code / 1_000) % 1_000, patch: code % 1_000 };
}

/** User-facing label for a version code, e.g. 1001 -> "v0.1.1" (legacy 17 -> "v0.0.17"). */
export function versionLabel(code: number): string {
  const { major, minor, patch } = versionDecode(code);
  return `v${major}.${minor}.${patch}`;
}
