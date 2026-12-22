// Pictures of the site's screens without a server: a built site folder plus recorded API answers.
//   bun scripts/shots.ts <site folder> <fixtures.json> <out folder> name=WIDTHxHEIGHT:/path[?click=Button text] ...
import { existsSync, mkdirSync, mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const [site, fixturesPath, out, ...shots] = process.argv.slice(2);
const root = resolve(site);
const fixtures = JSON.parse(readFileSync(fixturesPath, "utf8"));
const server = Bun.serve({
  port: 0,
  async fetch(req) {
    const path = decodeURIComponent(new URL(req.url).pathname);
    if (path in fixtures) return Response.json(fixtures[path]);
    if (path.startsWith("/art/")) {
      const art = join(root, "..", "art", path.slice(5));
      return existsSync(art) ? new Response(Bun.file(art)) : new Response("", { status: 404 });
    }
    if (path.startsWith("/api/")) return Response.json({}, { status: path === "/api/events" ? 204 : 200 });
    const file = join(root, path);
    return new Response(Bun.file(file.startsWith(root) && path !== "/" && existsSync(file) ? file : join(root, "index.html")));
  },
});

const chrome = process.env.CHROME ?? "google-chrome";
const proc = Bun.spawn([chrome, "--headless=new", "--no-sandbox", "--hide-scrollbars", "--mute-audio", "--remote-debugging-port=0", `--user-data-dir=${mkdtempSync(join(tmpdir(), "shots-"))}`, "about:blank"], { stdout: "ignore", stderr: "pipe" });
let step = "starting Chrome";
let screen = async () => "";
setTimeout(async () => {
  console.error(`gave up after 90 s at: ${step}\nSAW ${errors.join(" | ").slice(0, 600)}\nSAW ${(await screen()).replace(/\s+/g, " ").slice(0, 600)}`);
  proc.kill();
  process.exit(2);
}, 90_000);
const port = await new Promise<string>((done, fail) => {
  let said = "";
  void (async () => {
    for await (const chunk of proc.stderr) {
      if (said.length < 20_000) said += new TextDecoder().decode(chunk);
      const hit = /DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)/.exec(said);
      if (hit) done(hit[1]);
    }
    fail(new Error(`Chrome did not start: ${said}`));
  })();
});
const targets = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()) as { type: string; webSocketDebuggerUrl: string }[];
const ws = new WebSocket(targets.find((t) => t.type === "page")!.webSocketDebuggerUrl);
await new Promise((r) => (ws.onopen = r));
let seq = 0;
let errors: string[] = [];
let onLoad = () => {};
const waiting = new Map<number, (v: any) => void>();
ws.onmessage = (e) => {
  const m = JSON.parse(String(e.data));
  if (m.id) waiting.get(m.id)?.(m.result ?? m.error);
  else if (m.method === "Page.loadEventFired") onLoad();
  else if (m.method === "Runtime.exceptionThrown") errors.push(m.params.exceptionDetails.exception?.description ?? m.params.exceptionDetails.text);
};
const send = (method: string, params: object = {}) =>
  new Promise<any>((r) => {
    waiting.set(++seq, r);
    ws.send(JSON.stringify({ id: seq, method, params }));
  });
const js = async (expression: string) => (await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true })).result?.value;
// Resolves once the app has finished loading its data and every picture and font is painted.
const drawn = `new Promise(done => {
  const ready = () => document.querySelector('#root')?.childElementCount && !/Loading[a-z ]{0,30}…|Connecting to your/.test(document.body.innerText);
  const finish = async () => {
    document.images && [...document.images].forEach(x => x.loading = 'eager');
    await Promise.all([...document.images].map(x => x.decode().catch(() => {})));
    await Promise.all([...document.querySelectorAll('[data-art]')].map(e => new Promise(r => { const i = new Image(); i.onload = i.onerror = r; i.src = e.dataset.art })));
    await document.fonts.ready;
    requestAnimationFrame(() => requestAnimationFrame(done));
  };
  if (ready()) return finish();
  new MutationObserver((_, o) => { if (ready()) { o.disconnect(); finish() } }).observe(document, { childList: true, subtree: true, characterData: true });
})`;
screen = async () => String(await js("document.body.innerText"));
await send("Page.enable");
await send("Runtime.enable");
mkdirSync(out, { recursive: true });
let bad = 0;
for (const spec of shots) {
  const name = spec.slice(0, spec.indexOf("="));
  step = name;
  const [size, ...rest] = spec.slice(spec.indexOf("=") + 1).split(":");
  const [width, height] = size.split("x").map(Number);
  const target = new URL(rest.join(":"), `http://127.0.0.1:${server.port}/`);
  const click = target.searchParams.get("click");
  errors = [];
  await send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: width < 600 ? 2 : 1, mobile: width < 600 });
  const loaded = new Promise<void>((r) => (onLoad = r));
  await send("Page.navigate", { url: target.href });
  await loaded;
  await js(drawn);
  if (click) {
    const hit = await js(`(() => { const b = [...document.querySelectorAll('button,a')].find(b => b.offsetParent && b.textContent.trim().startsWith(${JSON.stringify(click)})); b?.click(); return !!b })()`);
    if (!hit) errors.push(`no button starting "${click}"`);
    await js(drawn);
  }
  const page = await js(`({ w: document.documentElement.scrollWidth, h: document.documentElement.scrollHeight })`);
  const png = await send("Page.captureScreenshot", { format: "png", captureBeyondViewport: true, clip: { x: 0, y: 0, width, height: Math.min(Math.max(height, page.h), height * 3), scale: 1 } });
  await Bun.write(join(out, `${name}.png`), Buffer.from(png.data, "base64"));
  const over = page.w > width ? ` OVERFLOWS sideways (${page.w}px)` : "";
  if (over || errors.length) bad++;
  console.log(`${name} ${width}x${page.h}${over}${errors.length ? ` ERRORS: ${errors.join(" | ").slice(0, 300)}` : ""}`);
}
proc.kill();
server.stop(true);
process.exit(bad ? 1 : 0);
