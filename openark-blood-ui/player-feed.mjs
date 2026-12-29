// The release feed for player-check.ps1: api.github.com, github.com and the site, answered from a folder on this
// machine. `fault.json` in that folder makes one answer `slow`, or `stall` halfway.
import { appendFileSync, existsSync, readFileSync, statSync } from "node:fs";
import { createServer } from "node:https";
import { join } from "node:path";

const root = process.argv[2];
const read = (name) => JSON.parse(readFileSync(join(root, name), "utf8"));

createServer({ pfx: readFileSync(join(root, "feed.pfx")), passphrase: "feed" }, (req, res) => {
  const url = `https://${req.headers.host}${req.url}`;
  const file = read("routes.json")[url];
  const fault = existsSync(join(root, "fault.json")) ? read("fault.json") : {};
  const kind = fault.match && url.includes(fault.match) ? fault.kind : "";
  appendFileSync(join(root, "requests.log"), `${kind || "ok"} ${file ? 200 : 404} ${url}\n`);
  if (!file) return res.writeHead(404).end();
  const body = readFileSync(file);
  res.writeHead(200, { "content-length": statSync(file).size, "content-type": "application/octet-stream" });
  // Signal only after the socket accepted the partial body. Each scenario
  // has its own marker, so a previous request cannot satisfy the next one.
  const sent = (err) => { if (!err) appendFileSync(join(root, kind + ".ready"), "sent\n"); };
  if (kind === "stall") return res.write(body.subarray(0, body.length >> 1), sent);
  if (kind !== "slow") return res.end(body);
  let at = 0;
  const step = setInterval(() => {
    if (res.destroyed || at >= body.length) { clearInterval(step); return res.end(); }
    const chunk = body.subarray(at, at + 32768);
    at += chunk.length;
    res.write(chunk, at === 65536 ? sent : undefined);
  }, 100);
}).listen(443, "127.0.0.1", () => console.log("feed up"));
