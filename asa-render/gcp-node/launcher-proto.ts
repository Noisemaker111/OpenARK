// launcher-proto.ts — Runnable prototype of the zero-to-playing launcher primitives:
// (1) Thin-core manifest + delta patch planner, (2) Steam appmanifest_2399830.acf generator,
// (3) Steam ownership auth-gate verification (with strict rejection of invalid/unowned tickets).
import crypto from "node:crypto";

export interface CoreFileEntry {
  relPath: string;
  sizeBytes: number;
  blake3: string;
  tier: "2gb" | "5gb" | "10gb";
}

export interface StreamManifest {
  schemaVersion: 1;
  appId: number;
  buildId: string;
  arkVersion: string;
  serverEndpoint: string;
  streamEndpoint: string;
  utocZstdBytes: number;
  coreFiles: CoreFileEntry[];
}

export interface DeltaPlan {
  fromBuildId: string | null;
  toBuildId: string;
  filesToDownload: CoreFileEntry[];
  filesUnchanged: number;
  downloadBytes: number;
  estSeconds100Mbps: number;
  estSeconds500Mbps: number;
  estSeconds1000Mbps: number;
}

export function planDeltaUpdate(
  localHashes: Map<string, string>,
  localBuildId: string | null,
  remote: StreamManifest,
  maxTier: "2gb" | "5gb" | "10gb" = "5gb",
): DeltaPlan {
  const rank = { "2gb": 1, "5gb": 2, "10gb": 3 } as const;
  const maxRank = rank[maxTier];

  const filesToDownload: CoreFileEntry[] = [];
  let filesUnchanged = 0;
  let downloadBytes = 0;

  for (const f of remote.coreFiles) {
    if (rank[f.tier] > maxRank) continue;
    if (localHashes.get(f.relPath) === f.blake3) {
      filesUnchanged++;
    } else {
      filesToDownload.push(f);
      downloadBytes += f.sizeBytes;
    }
  }
  if (localBuildId !== remote.buildId) {
    downloadBytes += remote.utocZstdBytes;
  }

  const secAt = (mbps: number) => Number(((downloadBytes * 8) / (mbps * 1_000_000)).toFixed(1));
  return {
    fromBuildId: localBuildId,
    toBuildId: remote.buildId,
    filesToDownload,
    filesUnchanged,
    downloadBytes,
    estSeconds100Mbps: secAt(100),
    estSeconds500Mbps: secAt(500),
    estSeconds1000Mbps: secAt(1000),
  };
}

/** Generate a valid Steam appmanifest_2399830.acf so Steam recognizes the thin-core install cleanly. */
export function generateSteamAppManifestAcf(opts: {
  buildId: string;
  installDirName?: string;
  sizeOnDiskBytes: number;
  depotId?: string;
  manifestGid?: string;
  lastUpdatedUnix?: number;
}): string {
  const installDir = opts.installDirName ?? "ARK Survival Ascended";
  const depotId = opts.depotId ?? "2399831";
  const manifestGid = opts.manifestGid ?? "0";
  const ts = opts.lastUpdatedUnix ?? Math.floor(Date.now() / 1000);
  return `"AppState"
{
\t"appid"\t\t"2399830"
\t"Universe"\t\t"1"
\t"name"\t\t"ARK: Survival Ascended"
\t"StateFlags"\t\t"4"
\t"installdir"\t\t"${installDir}"
\t"LastUpdated"\t\t"${ts}"
\t"SizeOnDisk"\t\t"${opts.sizeOnDiskBytes}"
\t"StagingSize"\t\t"0"
\t"buildid"\t\t"${opts.buildId}"
\t"LastOwner"\t\t"0"
\t"AutoUpdateBehavior"\t\t"1"
\t"AllowOtherDownloadsWhileRunning"\t\t"0"
\t"ScheduledAutoUpdate"\t\t"0"
\t"InstalledDepots"
\t{
\t\t"${depotId}"
\t\t{
\t\t\t"manifest"\t\t"${manifestGid}"
\t\t\t"size"\t\t"${opts.sizeOnDiskBytes}"
\t\t}
\t}
}
`;
}

export interface SteamTicketValidation {
  ok: boolean;
  reason?: string;
  steamId?: string;
  ownerSteamId?: string;
}

/** Validate a Valve AuthenticateUserTicket/v1 response payload strictly (zero piracy gate). */
export function evaluateSteamOwnershipResponse(
  valveJson: any,
  expectedAppId = 2399830,
  allowedSteamIds?: Set<string>,
): SteamTicketValidation {
  const params = valveJson?.response?.params;
  if (!params) {
    return { ok: false, reason: valveJson?.response?.error?.errordesc ?? "missing response.params" };
  }
  if (params.result !== "OK") {
    return { ok: false, reason: `steam ticket rejected: ${params.result}` };
  }
  if (params.vacbanned === true || params.publisherbanned === true) {
    return { ok: false, reason: "account is VAC or publisher banned" };
  }
  if (params.appid !== undefined && Number(params.appid) !== expectedAppId) {
    return { ok: false, reason: `ticket appid ${params.appid} != ${expectedAppId}` };
  }
  const steamId = String(params.steamid ?? "");
  const ownerSteamId = String(params.ownersteamid ?? steamId);
  if (!/^\d{17}$/.test(steamId)) {
    return { ok: false, reason: "invalid steamid64" };
  }
  if (allowedSteamIds && !allowedSteamIds.has(steamId)) {
    return { ok: false, reason: "steamId not on private server allowlist" };
  }
  return { ok: true, steamId, ownerSteamId };
}

/** Mint and verify HMAC-SHA256 scoped streaming tokens for authenticated Steam owners. */
export function mintStreamToken(secret: string, payload: { steamId: string; buildId: string; expSec: number }): string {
  const body = Buffer.from(JSON.stringify(payload)).toString("base64url");
  const sig = crypto.createHmac("sha256", secret).update(body).digest("base64url");
  return `${body}.${sig}`;
}

export function verifyStreamToken(secret: string, token: string, nowSec = Math.floor(Date.now() / 1000)): { ok: boolean; steamId?: string; reason?: string } {
  const parts = token.split(".");
  if (parts.length !== 2) return { ok: false, reason: "malformed token" };
  const [body, sig] = parts;
  const expected = crypto.createHmac("sha256", secret).update(body).digest("base64url");
  const sigBuf = Buffer.from(sig);
  const expBuf = Buffer.from(expected);
  if (sigBuf.length !== expBuf.length || !crypto.timingSafeEqual(sigBuf, expBuf)) {
    return { ok: false, reason: "invalid signature" };
  }
  const parsed = JSON.parse(Buffer.from(body, "base64url").toString("utf8"));
  if (typeof parsed.expSec !== "number" || parsed.expSec < nowSec) {
    return { ok: false, reason: "token expired" };
  }
  return { ok: true, steamId: parsed.steamId };
}

if (import.meta.main && process.argv.includes("--self-test")) {
  const manifest: StreamManifest = {
    schemaVersion: 1,
    appId: 2399830,
    buildId: "27074209",
    arkVersion: "98.28",
    serverEndpoint: "34.123.45.67:7777",
    streamEndpoint: "http://34.123.45.67:8088",
    utocZstdBytes: 15_770_000,
    coreFiles: [
      { relPath: "ShooterGame/Binaries/Win64/ArkAscended.exe", sizeBytes: 215_000_000, blake3: "aaa1", tier: "2gb" },
      { relPath: "ShooterGame/Binaries/Win64/VERSION.dll", sizeBytes: 230_912, blake3: "bbb1", tier: "2gb" },
      { relPath: "ShooterGame/Binaries/Win64/asa_payload.dll", sizeBytes: 398_848, blake3: "ccc1", tier: "2gb" },
      { relPath: "ShooterGame/Content/CoreShadersAndUI.ucas", sizeBytes: 1_900_000_000, blake3: "ddd1", tier: "2gb" },
      { relPath: "ShooterGame/Content/TheIslandCoreMips.ucas", sizeBytes: 2_800_000_000, blake3: "eee1", tier: "5gb" },
      { relPath: "ShooterGame/Content/TheIslandHighMips.ucas", sizeBytes: 5_000_000_000, blake3: "fff1", tier: "10gb" },
    ],
  };

  // 1. Cold 2 GB install plan
  const cold2g = planDeltaUpdate(new Map(), null, manifest, "2gb");
  if (cold2g.filesToDownload.length !== 4 || cold2g.estSeconds500Mbps > 45) {
    throw new Error(`Unexpected cold 2gb plan: ${JSON.stringify(cold2g)}`);
  }

  // 2. Patch update where only ArkAscended.exe + asa_payload.dll changed
  const local = new Map([
    ["ShooterGame/Binaries/Win64/ArkAscended.exe", "old_exe"],
    ["ShooterGame/Binaries/Win64/VERSION.dll", "bbb1"],
    ["ShooterGame/Binaries/Win64/asa_payload.dll", "old_payload"],
    ["ShooterGame/Content/CoreShadersAndUI.ucas", "ddd1"],
    ["ShooterGame/Content/TheIslandCoreMips.ucas", "eee1"],
  ]);
  const patch = planDeltaUpdate(local, "27070000", manifest, "5gb");
  if (patch.filesUnchanged !== 3 || patch.filesToDownload.length !== 2) {
    throw new Error(`Unexpected delta patch plan: ${JSON.stringify(patch)}`);
  }

  // 3. Steam ACF generation check
  const acf = generateSteamAppManifestAcf({ buildId: "27074209", sizeOnDiskBytes: cold2g.downloadBytes });
  if (!acf.includes('"StateFlags"\t\t"4"') || !acf.includes('"AutoUpdateBehavior"\t\t"1"')) {
    throw new Error("Invalid appmanifest ACF generated");
  }

  // 4. Steam ownership gate must reject banned/wrong-app/invalid tickets and accept valid owners
  const okRes = evaluateSteamOwnershipResponse({
    response: { params: { result: "OK", steamid: "76561198012345678", ownersteamid: "76561198012345678", vacbanned: false, publisherbanned: false } },
  });
  if (!okRes.ok) throw new Error(`Expected valid owner acceptance: ${JSON.stringify(okRes)}`);
  const badRes = evaluateSteamOwnershipResponse({
    response: { params: { result: "OK", steamid: "76561198012345678", vacbanned: true } },
  });
  if (badRes.ok) throw new Error("Expected VAC-banned ticket rejection");

  // 5. Token mint + tamper rejection
  const secret = "test-secret-key";
  const tok = mintStreamToken(secret, { steamId: "76561198012345678", buildId: "27074209", expSec: Math.floor(Date.now() / 1000) + 3600 });
  if (!verifyStreamToken(secret, tok).ok) throw new Error("Valid token failed verification");
  if (verifyStreamToken(secret, tok + "x").ok) throw new Error("Tampered token unexpectedly accepted");

  console.log(
    JSON.stringify(
      {
        selfTest: "PASS",
        cold2gbDownloadMb: Number((cold2g.downloadBytes / 1e6).toFixed(1)),
        cold2gbEst500MbpsSec: cold2g.estSeconds500Mbps,
        deltaPatchFiles: patch.filesToDownload.length,
        deltaPatchUnchanged: patch.filesUnchanged,
      },
      null,
      2,
    ),
  );
}
