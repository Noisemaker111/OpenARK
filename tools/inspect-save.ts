// inspect-save — Inspect an ASA SQLite .ark save file: table row counts, blob sizes, and compression/overhead stats.
import { Database } from "bun:sqlite";
import { existsSync, statSync } from "node:fs";
import path from "node:path";
import { main, need, step } from "../lib/run";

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
        // Sum value blob length if a 'value' column exists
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
      db.close();
    });
  },
  { report: true },
);
