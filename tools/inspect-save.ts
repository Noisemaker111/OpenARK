// inspect-save — Inspect an ASA SQLite .ark save file: table row counts, blob sizes, live wild dinos, and full AHibernationManager spatial/species census.
import { Database } from "bun:sqlite";
import { existsSync, statSync } from "node:fs";
import path from "node:path";
import { main, need, step } from "../lib/run";

interface HiberEntity {
  x: number;
  y: number;
  z: number;
  wakeRadius: number;
  classId: number;
  className: string;
}

function shortClass(fullPath: string): string {
  const dot = fullPath.lastIndexOf(".");
  return dot >= 0 ? fullPath.slice(dot + 1) : fullPath;
}

/** Decode ASA `custom["GameModeCustomBytes"]` `AHibernationManager` block (`0xCCAA1122`, v10..v15). */
function decodeHibernationBlock(buf: Buffer): {
  version: number;
  classes: string[];
  entities: HiberEntity[];
  payloadBytes: number;
} | null {
  const magicIdx = buf.indexOf(Buffer.from([0x22, 0x11, 0xaa, 0xcc]));
  if (magicIdx < 4) return null;
  const version = buf.readInt32LE(magicIdx - 4);
  let off = magicIdx + 4;
  const readI32 = () => {
    const v = buf.readInt32LE(off);
    off += 4;
    return v;
  };
  const readF32 = () => {
    const v = buf.readFloatLE(off);
    off += 4;
    return v;
  };
  const readF64 = () => {
    const v = buf.readDoubleLE(off);
    off += 8;
    return v;
  };
  const readStr = () => {
    const len = readI32();
    if (len === 0) return "";
    if (len < 0) {
      const bytes = -len * 2;
      const s = buf.subarray(off, off + bytes - 2).toString("utf16le");
      off += bytes;
      return s;
    }
    const s = buf.subarray(off, off + len - 1).toString("latin1");
    off += len;
    return s;
  };

  const nClasses = readI32();
  const classes: string[] = [];
  for (let i = 0; i < nClasses; i++) classes.push(readStr());
  const nIds = readI32();
  const idToClass = new Map<number, string>();
  for (let i = 0; i < nIds; i++) {
    const id = readI32();
    if (i < classes.length) idToClass.set(id, shortClass(classes[i]));
  }
  if (version >= 11) {
    const nFlags = readI32();
    off += nFlags;
  }
  const n7B0 = readI32();
  off += n7B0 * 4;
  const n7A0 = readI32();
  off += n7A0 * 8;

  const nEntities = readI32();
  const entitiesStart = off;
  const entities: HiberEntity[] = [];

  for (let i = 0; i < nEntities && off + 32 <= buf.length; i++) {
    const x = readF64();
    const y = readF64();
    const z = readF64();
    const wakeRadius = readF32();
    const spawnDataLen = readI32();
    if (spawnDataLen < 0 || off + spawnDataLen > buf.length) break;
    off += spawnDataLen;
    const extraDataLen = readI32();
    if (extraDataLen < 0 || off + extraDataLen > buf.length) break;
    off += extraDataLen;
    const classId = readI32();

    if (version >= 12) {
      // +4C(i32), +50(u64), +58(i32), +5C(i32), +60(i32), +64(i32), +68(6B), +6E(u8), +6F(u8) = 36 bytes
      off += 36;
    }
    if (version >= 13) {
      off += 4; // +70(i32)
    }
    if (version >= 14) {
      off += 8; // +74(i32), +78(i32)
      const n80 = readI32();
      if (n80 < 0 || off + n80 * 4 > buf.length) break;
      off += n80 * 4;
      const n90 = readI32();
      if (n90 < 0 || off + n90 * 4 > buf.length) break;
      off += n90 * 4;
    }
    if (version >= 15) {
      off += 8; // +A0(i32), +A4(i32)
      const nA8 = readI32();
      // +A8 is TArray<FGuid> or TArray<...> (empty for wild dinos; break safely if non-empty)
      if (nA8 !== 0) break;
    }

    entities.push({
      x,
      y,
      z,
      wakeRadius,
      classId,
      className: idToClass.get(classId) ?? `Class#${classId}`,
    });
  }

  return {
    version,
    classes: classes.map(shortClass),
    entities,
    payloadBytes: buf.length - entitiesStart,
  };
}

main(
  "inspect-save",
  async (args) => {
    const defaultSave = path.join(
      process.env.ASA_SERVER_DIR ?? "C:\\Users\\Jk101\\asa-server",
      "server",
      "ShooterGame",
      "Saved",
      "AsaBench",
      "TheIsland_WP",
      "TheIsland_WP.ark",
    );
    const savePath = args[0] ?? defaultSave;
    await need("save file exists", () => existsSync(savePath) || `missing ${savePath}`);

    await step("inspect-sqlite", async () => {
      const st = statSync(savePath);
      console.log(`Save: ${savePath} (${(st.size / (1024 * 1024)).toFixed(2)} MB)`);
      const db = new Database(savePath, { readonly: true });
      const tables = db.query("SELECT name, sql FROM sqlite_master WHERE type='table'").all() as {
        name: string;
        sql: string;
      }[];
      for (const t of tables) {
        const cnt = db.query(`SELECT COUNT(*) AS n FROM "${t.name}"`).get() as { n: number };
        console.log(`\nTable ${t.name}: ${cnt.n.toLocaleString()} rows`);
        console.log(`  Schema: ${t.sql}`);
        if (t.sql.toLowerCase().includes("value")) {
          const sz = db
            .query(`SELECT SUM(LENGTH(value)) AS total_b, AVG(LENGTH(value)) AS avg_b, MAX(LENGTH(value)) AS max_b FROM "${t.name}"`)
            .get() as { total_b: number | null; avg_b: number | null; max_b: number | null };
          if (sz.total_b) {
            console.log(
              `  Value blobs: total=${(sz.total_b / (1024 * 1024)).toFixed(2)} MB | avg=${Math.round(sz.avg_b ?? 0)} B | max=${sz.max_b} B`,
            );
          }
        }
      }

      // Live wild dino census in `game` table
      const gameRows = db.query("SELECT value FROM game").all() as { value: Uint8Array }[];
      let liveDinoActors = 0;
      let liveStatusRows = 0;
      const liveSpecies = new Map<string, number>();
      for (const r of gameRows) {
        const b = Buffer.from(r.value);
        if (b.length >= 20) {
          const slen = b.readInt32LE(16);
          if (slen > 0 && slen < 256 && 20 + slen <= b.length) {
            const name = b.subarray(20, 20 + slen - 1).toString("latin1");
            if (name.startsWith("DinoCharacterStatus_")) {
              liveStatusRows++;
            } else if (/Character_BP|DinoCharacter|Character_C/i.test(name)) {
              liveDinoActors++;
              const base = name.replace(/_C_\d+$/, "_C").replace(/_\d+$/, "");
              liveSpecies.set(base, (liveSpecies.get(base) ?? 0) + 1);
            }
          }
        }
      }

      // Hibernated wild dino census in `custom["GameModeCustomBytes"]`
      const gmRow = db.query('SELECT value FROM custom WHERE key = "GameModeCustomBytes"').get() as {
        value: Uint8Array;
      } | null;
      const hiber = gmRow ? decodeHibernationBlock(Buffer.from(gmRow.value)) : null;

      console.log("\n=== WILD DINO MAP CENSUS ===");
      const hiberCount = hiber?.entities.length ?? 0;
      console.log(
        `  Total Wild Dinos: ${(hiberCount + liveDinoActors).toLocaleString()} (Hibernated: ${hiberCount.toLocaleString()} | Live/Stasised: ${liveDinoActors.toLocaleString()}, StatusRows: ${liveStatusRows.toLocaleString()})`,
      );
      if (hiber && hiber.entities.length > 0) {
        const avgB = hiber.payloadBytes / hiber.entities.length;
        console.log(
          `  Hibernation Block: v${hiber.version} | ${hiber.classes.length} species | ${(hiber.payloadBytes / (1024 * 1024)).toFixed(2)} MB (${avgB.toFixed(1)} B/dino)`,
        );
        // Spatial spread across the 4 map quadrants (NW/NE/SW/SE around origin 0,0) + bounds
        let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity, minZ = Infinity, maxZ = -Infinity;
        let nw = 0, ne = 0, sw = 0, se = 0;
        const grid4x4 = new Array<number>(16).fill(0);
        const bySpecies = new Map<string, number>();
        for (const e of hiber.entities) {
          if (e.x < minX) minX = e.x;
          if (e.x > maxX) maxX = e.x;
          if (e.y < minY) minY = e.y;
          if (e.y > maxY) maxY = e.y;
          if (e.z < minZ) minZ = e.z;
          if (e.z > maxZ) maxZ = e.z;
          if (e.y < 0) {
            if (e.x < 0) nw++; else ne++;
          } else {
            if (e.x < 0) sw++; else se++;
          }
          // TheIsland_WP spans roughly [-340000, +340000] in X and Y
          const gx = Math.min(3, Math.max(0, Math.floor(((e.x + 340000) / 680000) * 4)));
          const gy = Math.min(3, Math.max(0, Math.floor(((e.y + 340000) / 680000) * 4)));
          grid4x4[gy * 4 + gx]++;
          bySpecies.set(e.className, (bySpecies.get(e.className) ?? 0) + 1);
        }
        const populatedSectors = grid4x4.filter((c) => c > 0).length;
        console.log(
          `  Spatial Bounds:   X=[${Math.round(minX)}, ${Math.round(maxX)}] Y=[${Math.round(minY)}, ${Math.round(maxY)}] Z=[${Math.round(minZ)}, ${Math.round(maxZ)}]`,
        );
        console.log(
          `  Quadrants:        NW=${nw.toLocaleString()} | NE=${ne.toLocaleString()} | SW=${sw.toLocaleString()} | SE=${se.toLocaleString()} (${populatedSectors}/16 4x4 sectors populated)`,
        );
        console.log(
          `  4x4 Sector Grid:  [${grid4x4.slice(0, 4).join(", ")}] / [${grid4x4.slice(4, 8).join(", ")}] / [${grid4x4.slice(8, 12).join(", ")}] / [${grid4x4.slice(12, 16).join(", ")}]`,
        );
        const notable = [
          "Rex_Character_BP_C",
          "Gigant_Character_BP_C",
          "Carcha_Character_BP_C",
          "Quetz_Character_BP_C",
          "Mosa_Character_BP_C",
          "Tusoteuthis_Character_BP_C",
          "Yutyrannus_Character_BP_C",
          "Therizino_Character_BP_C",
          "Thylacoleo_Character_BP_C",
          "Spino_Character_BP_C",
          "Argent_Character_BP_C",
          "Titanosaur_Character_BP_C",
          "Rhynio_Character_BP_C",
          "MegaRex_Character_BP_C",
          "MegaCarno_Character_BP_C",
          "MegaRaptor_Character_BP_C",
          "MegaMegalodon_Character_BP_C",
          "Equus_Character_BP_Unicorn_C",
          "Basilosaurus_Character_BP_C",
          "Plesiosaur_Character_BP_C",
        ];
        const notableHits = notable
          .map((k) => [k.replace(/_Character_BP_C$/, ""), (bySpecies.get(k) ?? 0) + (liveSpecies.get(k) ?? 0)] as const)
          .filter(([, n]) => n > 0)
          .map(([name, n]) => `${name}=${n}`);
        console.log(`  Rare/Key Species: ${notableHits.join(", ")}`);
        const top10 = [...bySpecies.entries()]
          .sort((a, b) => b[1] - a[1])
          .slice(0, 10)
          .map(([k, n]) => `${k.replace(/_Character_BP_C$/, "")}=${n}`);
        console.log(`  Top 10 Hibernated: ${top10.join(", ")}`);
      }
      if (liveSpecies.size > 0) {
        const topLive = [...liveSpecies.entries()]
          .sort((a, b) => b[1] - a[1])
          .slice(0, 10)
          .map(([k, n]) => `${k.replace(/_Character_BP_C$/, "")}=${n}`);
        console.log(`  Top 10 Live:       ${topLive.join(", ")}`);
      }
      db.close();
    });
  },
  { report: true },
);
