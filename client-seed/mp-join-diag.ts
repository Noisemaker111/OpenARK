// mp-join-diag.ts — Offline binary + Steam manifest diagnostic for ASA Client (98.15) -> Wave 7 Server (98.28) join.
// Read-only: never mutates Steam install or launches game/server processes ($0 GCP).
// Usage:
//   bun client-seed/mp-join-diag.ts [--steam-check]

import { closeSync, existsSync, openSync, readdirSync, readFileSync, readSync } from "node:fs";
import path from "node:path";
import { inflateRawSync } from "node:zlib";

const CLIENT_EXE =
  "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended\\ShooterGame\\Binaries\\Win64\\ArkAscended.exe";
const SERVER_EXE =
  "C:\\Users\\Jk101\\asa-server\\server\\ShooterGame\\Binaries\\Win64\\ArkAscendedServer.exe";
const CLIENT_ENGINE_INI =
  "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended\\ShooterGame\\Saved\\Config\\Windows\\Engine.ini";
const SERVER_ENGINE_INI =
  "C:\\Users\\Jk101\\asa-server\\server\\ShooterGame\\Saved\\Config\\WindowsServer\\Engine.ini";
const STEAM_USER_MODULE =
  "C:\\Users\\Jk101\\asa-server\\steam-tools\\node_modules\\steam-user\\index.js";

function readRvaBytes(exePath: string, rva: number, len: number): Buffer {
  const fd = openSync(exePath, "r");
  try {
    const hdr = Buffer.alloc(4096);
    readSync(fd, hdr, 0, 4096, 0);
    const peOff = hdr.readUInt32LE(0x3c);
    const numSec = hdr.readUInt16LE(peOff + 6);
    const optSz = hdr.readUInt16LE(peOff + 20);
    const secOff = peOff + 24 + optSz;
    for (let i = 0; i < numSec; i++) {
      const o = secOff + i * 40;
      const va = hdr.readUInt32LE(o + 12);
      const vsz = hdr.readUInt32LE(o + 8);
      const rawSz = hdr.readUInt32LE(o + 16);
      const rawPtr = hdr.readUInt32LE(o + 20);
      if (rva >= va && rva < va + Math.max(vsz, rawSz)) {
        const delta = rva - va;
        if (delta >= rawSz) return Buffer.alloc(len);
        const out = Buffer.alloc(len);
        readSync(fd, out, 0, len, rawPtr + delta);
        return out;
      }
    }
    throw new Error(`RVA 0x${rva.toString(16)} not mapped in ${exePath}`);
  } finally {
    closeSync(fd);
  }
}

function readVarint(b: Uint8Array, pos: number): [number, number] {
  let lo = 0n;
  let shift = 0n;
  while (true) {
    const x = BigInt(b[pos++]);
    lo |= (x & 0x7fn) << shift;
    if ((x & 0x80n) === 0n) return [Number(lo), pos];
    shift += 7n;
  }
}

function findAccountConfig(): string {
  const stack = [path.join(process.env.LOCALAPPDATA ?? "", "IsolatedStorage")];
  while (stack.length > 0) {
    const cur = stack.pop()!;
    if (!existsSync(cur)) continue;
    for (const ent of readdirSync(cur, { withFileTypes: true })) {
      const full = path.join(cur, ent.name);
      if (ent.isDirectory()) stack.push(full);
      else if (ent.name.toLowerCase() === "account.config") return full;
    }
  }
  throw new Error("DepotDownloader account.config not found");
}

function readToken(username: string): string {
  const dec = inflateRawSync(readFileSync(findAccountConfig()));
  let pos = 0;
  while (pos < dec.length) {
    const [tag, p1] = readVarint(dec, pos);
    const fn = tag >>> 3;
    const wt = tag & 7;
    if (wt !== 2) break;
    const [len, p2] = readVarint(dec, p1);
    if (fn === 4) {
      let mp = p2;
      const mend = p2 + len;
      let k = "";
      let v = "";
      while (mp < mend) {
        const [mt, mp1] = readVarint(dec, mp);
        const [ml, mp2] = readVarint(dec, mp1);
        const s = dec.subarray(mp2, mp2 + ml).toString("utf8");
        if ((mt >>> 3) === 1) k = s;
        else if ((mt >>> 3) === 2) v = s;
        mp = mp2 + ml;
      }
      if (k.toLowerCase() === username.toLowerCase()) return v;
    }
    pos = p2 + len;
  }
  throw new Error(`Refresh token for ${username} not found`);
}

async function peekSteamPublicBranches(username = "noisemaker11") {
  const mod = await import(STEAM_USER_MODULE);
  const SteamUser = mod.default ?? mod;
  const client = new SteamUser();
  const info = await new Promise<any>((resolve, reject) => {
    const timer = setTimeout(() => {
      try {
        client.logOff();
      } catch {}
      reject(new Error("Steam CM productInfo timeout"));
    }, 25_000);
    client.on("loggedOn", async () => {
      try {
        const res = await client.getProductInfo([2399830, 2430930], []);
        clearTimeout(timer);
        try {
          client.logOff();
        } catch {}
        resolve(res);
      } catch (e) {
        clearTimeout(timer);
        try {
          client.logOff();
        } catch {}
        reject(e);
      }
    });
    client.on("error", (e: Error) => {
      clearTimeout(timer);
      reject(e);
    });
    client.logOn({ refreshToken: readToken(username), logonID: 782 });
  });

  const cApp = info.apps[2399830]?.appinfo;
  const sApp = info.apps[2430930]?.appinfo;
  return {
    clientApp2399830: {
      buildId: cApp?.depots?.branches?.public?.buildid,
      depot2399831Manifest: cApp?.depots?.["2399831"]?.manifests?.public?.gid,
      sizeBytes: Number(cApp?.depots?.["2399831"]?.manifests?.public?.size ?? 0),
    },
    serverApp2430930: {
      buildId: sApp?.depots?.branches?.public?.buildid,
      depot2430931Manifest: sApp?.depots?.["2430931"]?.manifests?.public?.gid,
      sizeBytes: Number(sApp?.depots?.["2430931"]?.manifests?.public?.size ?? 0),
    },
  };
}

function inspectIni(iniPath: string) {
  if (!existsSync(iniPath)) return { exists: false, hasIpNetOverride: false, hasNullOss: false, hasOnlineEngineImpl: false };
  const txt = readFileSync(iniPath, "utf8");
  return {
    exists: true,
    hasIpNetOverride: /OnlineSubsystemUtils\.IpNetDriver/i.test(txt),
    hasNullOss: /DefaultPlatformService\s*=\s*Null/i.test(txt),
    hasOnlineEngineImpl: /OnlineEngineInterfaceClassName\s*=\s*\/Script\/OnlineSubsystemUtils\.OnlineEngineInterfaceImpl/i.test(txt),
  };
}

async function main() {
  const doSteamCheck = process.argv.includes("--steam-check");

  // 1. Read verified ARK Major/Minor version immediates directly from PE64 .text
  // Server: 0x0146D2B0 = B8 62 00 00 00 C3 (mov eax, 98; ret), 0x0146D2D0 = B8 1C 00 00 00 C3 (mov eax, 28; ret)
  const srvMajBytes = readRvaBytes(SERVER_EXE, 0x0146d2b0, 6);
  const srvMinBytes = readRvaBytes(SERVER_EXE, 0x0146d2d0, 6);
  const srvMajor = srvMajBytes[0] === 0xb8 ? srvMajBytes.readUInt32LE(1) : -1;
  const srvMinor = srvMinBytes[0] === 0xb8 ? srvMinBytes.readUInt32LE(1) : -1;

  // Client: 0x0639F18E = 41 B9 0F 00 00 00 (mov r9d, 15), 0x0639F19B = 41 B8 62 00 00 00 (mov r8d, 98)
  const cliMinBytes = readRvaBytes(CLIENT_EXE, 0x0639f18e, 6);
  const cliMajBytes = readRvaBytes(CLIENT_EXE, 0x0639f19b, 6);
  const cliMinor = cliMinBytes[0] === 0x41 && cliMinBytes[1] === 0xb9 ? cliMinBytes.readUInt32LE(2) : -1;
  const cliMajor = cliMajBytes[0] === 0x41 && cliMajBytes[1] === 0xb8 ? cliMajBytes.readUInt32LE(2) : -1;

  // 2. Verify FNetworkVersion::IsNetworkCompatible RVAs & prologues
  const srvIsCompatPrologue = readRvaBytes(SERVER_EXE, 0x0140cb00, 8).toString("hex");
  const cliIsCompatPrologue = readRvaBytes(CLIENT_EXE, 0x016d7150, 8).toString("hex");

  // 3. Verify IoStoreOnDemand .data defaults in ArkAscended.exe
  const iasHttpEnabled = readRvaBytes(CLIENT_EXE, 0x0d9eb1cf, 1)[0];
  const iasOptionalBulk = readRvaBytes(CLIENT_EXE, 0x0d9eb1d0, 1)[0];
  const iasInstallCache = readRvaBytes(CLIENT_EXE, 0x0d9eb1d1, 1)[0];

  const report: Record<string, unknown> = {
    binaryVersions: {
      client: `${cliMajor}.${cliMinor}`,
      server: `${srvMajor}.${srvMinor}`,
      majorMatch: cliMajor === srvMajor,
      minorDelta: srvMinor - cliMinor,
      serverMajorGetterRva: "0x0146D2B0",
      serverMinorGetterRva: "0x0146D2D0",
      serverIsNetworkCompatibleRva: "0x0140CB00",
      clientIsNetworkCompatibleRva: "0x016D7150",
      prologuesVerified:
        srvIsCompatPrologue === "48895c2408574883" && cliIsCompatPrologue === "48895c2408574883",
    },
    ioStoreOnDemandDefaults: {
      "ias.HttpEnabled (0x0D9EB1CF)": iasHttpEnabled,
      "ias.HttpOptionalBulkDataEnabled (0x0D9EB1D0)": iasOptionalBulk,
      "iostore.OnDemandInstallCacheEnabled (0x0D9EB1D1)": iasInstallCache,
    },
    localIniState: {
      server: inspectIni(SERVER_ENGINE_INI),
      client: inspectIni(CLIENT_ENGINE_INI),
    },
  };

  if (doSteamCheck) {
    report.steamPublicManifests = await peekSteamPublicBranches();
  }

  console.log(JSON.stringify(report, null, 2));
  process.exit(0);
}

if (import.meta.main) {
  await main();
}
