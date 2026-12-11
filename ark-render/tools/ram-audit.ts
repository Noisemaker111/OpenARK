#!/usr/bin/env bun
//! Trigger and summarize 100%-accounted server RAM audits + symbolized jemalloc heap profiles on VPS testmaps.
// Usage:
//   bun tools/ram-audit.ts <testmap> [--save <path.json>] [--diff <prev.json>] [--top 35]
//   bun tools/ram-audit.ts parse-jeprof <jeprof-file> [--map <ShooterGameServer.map>] [--top 40]

import { spawnSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";

interface MapSym {
  start: number;
  end: number;
  name: string;
}

interface HeapStack {
  addrs: number[];
  curObjs: number;
  curBytes: number;
  cumObjs: number;
  cumBytes: number;
}

export function loadMap(path: string): MapSym[] {
  const out: MapSym[] = [];
  const text = readFileSync(path, "utf8");
  for (const line of text.split(/\r?\n/)) {
    if (!line.trim()) continue;
    const sp1 = line.indexOf(" ");
    if (sp1 < 0) continue;
    const sp2 = line.indexOf(" ", sp1 + 1);
    if (sp2 < 0) continue;
    const start = Number.parseInt(line.slice(0, sp1), 16);
    const size = Number.parseInt(line.slice(sp1 + 1, sp2), 16);
    const name = line.slice(sp2 + 1).trim();
    if (!Number.isNaN(start) && !Number.isNaN(size)) {
      out.push({ start, end: start + Math.max(size, 1), name });
    }
  }
  out.sort((a, b) => a.start - b.start);
  return out;
}

export function lookupSym(syms: MapSym[], addr: number): string {
  if (addr < 0x400000 || addr >= 0x6000000) {
    return `0x${addr.toString(16)}`;
  }
  let lo = 0;
  let hi = syms.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >>> 1;
    const s = syms[mid];
    if (addr < s.start) {
      hi = mid - 1;
    } else if (addr >= s.end) {
      lo = mid + 1;
    } else {
      return `${s.name}+0x${(addr - s.start).toString(16)}`;
    }
  }
  return `unmapped_0x${addr.toString(16)}`;
}

export function parseJeprof(text: string): { totalCurBytes: number; stacks: HeapStack[] } {
  const stacks: HeapStack[] = [];
  let totalCurBytes = 0;
  const lines = text.split(/\r?\n/);
  let curAddrs: number[] | null = null;
  for (const line of lines) {
    if (line.startsWith("MAPPED_LIBRARIES:")) break;
    if (line.startsWith("t*:") && curAddrs === null) {
      const m = /^t\*:\s+(\d+):\s+(\d+)/.exec(line);
      if (m) totalCurBytes = Number(m[2]);
      continue;
    }
    if (line.startsWith("@ ")) {
      curAddrs = line
        .slice(2)
        .trim()
        .split(/\s+/)
        .map((h) => Number.parseInt(h, 16))
        .filter((n) => !Number.isNaN(n));
      continue;
    }
    if (curAddrs !== null) {
      const m = /^\s*t\*:\s+(\d+):\s+(\d+)\s+\[\s*(\d+):\s+(\d+)\s*\]/.exec(line);
      if (m) {
        stacks.push({
          addrs: curAddrs,
          curObjs: Number(m[1]),
          curBytes: Number(m[2]),
          cumObjs: Number(m[3]),
          cumBytes: Number(m[4]),
        });
        curAddrs = null;
      }
    }
  }
  if (totalCurBytes === 0) {
    totalCurBytes = stacks.reduce((a, s) => a + s.curBytes, 0);
  }
  return { totalCurBytes, stacks };
}

function classifyStack(frames: string[]): string {
  const joined = frames.join(" | ");
  if (/physx|Px|BodySetup|PhysScene|Collision|Convex|TriangleMesh|HeightField|Landscape/i.test(joined)) return "PhysX/Collision/Landscape";
  if (/AnimSequence|AnimCompress|Animation|Skeleton|SkeletalMesh/i.test(joined)) return "Animation/Skeletal";
  if (/LinkerLoad|FLinker|Package|ExportMap|ImportMap|SerializeNameMap/i.test(joined)) return "LinkerLoad/Package";
  if (/Recast|Detour|NavMesh|NavOctree|Navigation/i.test(joined)) return "NavMesh/Navigation";
  if (/StaticMesh|InstancedStaticMesh|Foliage|ClusterTree/i.test(joined)) return "StaticMesh/ISM/Foliage";
  if (/StaticAllocateObject|StaticConstructObject|FUObjectArray|UObject/i.test(joined)) return "UObject/Allocation";
  if (/FName|NameEntry/i.test(joined)) return "FNamePool";
  if (/Texture|Material|Sound|Particle|Shader/i.test(joined)) return "ClientOnly(Tex/Mat/Snd/FX)";
  if (/Blueprint|UStruct|UFunction|UProperty|SerializeExpr/i.test(joined)) return "Blueprint/Reflection";
  return "Other/Engine";
}

function printJeprofSummary(jeprofText: string, mapPath: string, topN: number): void {
  const syms = loadMap(mapPath);
  const { totalCurBytes, stacks } = parseJeprof(jeprofText);
  stacks.sort((a, b) => b.curBytes - a.curBytes);
  const mb = (b: number) => (b / (1024 * 1024)).toFixed(1);
  console.log(`\n=== jemalloc live heap profile: ${mb(totalCurBytes)} MB across ${stacks.length} sampled stacks ===`);

  const byBucket = new Map<string, number>();
  const byLeaf = new Map<string, { bytes: number; objs: number; sampleStack: string }>();
  for (const s of stacks) {
    const frames = s.addrs.map((a) => lookupSym(syms, a));
    const bucket = classifyStack(frames);
    byBucket.set(bucket, (byBucket.get(bucket) ?? 0) + s.curBytes);
    // Pick first meaningful non-allocator frame as key
    const keyFrame =
      frames.find((f) => !/FMalloc|FMemory|operator new|Resize|TArray|0x7/.test(f)) ?? frames[0] ?? "unknown";
    const keyName = keyFrame.split("+")[0];
    const prev = byLeaf.get(keyName);
    if (prev) {
      prev.bytes += s.curBytes;
      prev.objs += s.curObjs;
    } else {
      byLeaf.set(keyName, { bytes: s.curBytes, objs: s.curObjs, sampleStack: frames.slice(0, 6).join(" <- ") });
    }
  }

  console.log("\nBy subsystem bucket (100% of sampled live heap):");
  for (const [k, v] of [...byBucket.entries()].sort((a, b) => b[1] - a[1])) {
    const pct = totalCurBytes > 0 ? ((v * 100) / totalCurBytes).toFixed(1) : "0.0";
    console.log(`  ${k.padEnd(28)} ${mb(v).padStart(8)} MB  (${pct.padStart(5)}%)`);
  }

  console.log(`\nTop ${topN} allocation owners (first non-allocator frame):`);
  for (const [k, v] of [...byLeaf.entries()].sort((a, b) => b[1].bytes - a[1].bytes).slice(0, topN)) {
    const pct = totalCurBytes > 0 ? ((v.bytes * 100) / totalCurBytes).toFixed(1) : "0.0";
    console.log(`  ${mb(v.bytes).padStart(7)} MB (${pct.padStart(5)}%, objs=${String(v.objs).padStart(6)})  ${k}`);
    console.log(`      ${v.sampleStack}`);
  }
}

/** Splits the one-round-trip audit output into the printed report and the saved JSON. Pure. */
export function splitAuditOutput(stdout: string): { report: string; json: string | null } {
  const i = stdout.indexOf(RAM_AUDIT_JSON_MARK);
  if (i < 0) return { report: stdout, json: null };
  return { report: stdout.slice(0, i), json: stdout.slice(i + RAM_AUDIT_JSON_MARK.length).replace(/^\r?\n/, "") };
}

const RAM_AUDIT_JSON_MARK = "===RAM_AUDIT_JSON===";

function runRemoteAudit(testmap: string, topN: number, savePath?: string): void {
  // The name lands inside a remote shell script; refuse anything that is not a plain testmap alias.
  if (!/^[A-Za-z0-9._-]+$/.test(testmap)) {
    console.error(`invalid testmap name: ${JSON.stringify(testmap)}`);
    process.exit(2);
  }
  // One round trip: wait on inotify (watch-run, no sleep poll), print the report, and append the JSON
  // after a marker when --save wants it (it used to take a second ssh exec just to cat it).
  const script = `
set -euo pipefail
state="/srv/ark/testmaps/${testmap}/state"
rm -f "$state/ram-audit.json" "$state/ram-audit.txt" "$state/ram-audit.jeprof"
touch "$state/ram-audit.req"
if ! watch-run wait --file "$state/ram-audit.json" --stall 20 --quiet; then
  echo "ERROR: ram-audit.json did not appear in $state" >&2
  exit 1
fi
cat "$state/ram-audit.txt"
if [ -f "$state/ram-audit.jeprof" ]; then
  echo "===JEPROF_READY==="
  ls -lh "$state/ram-audit.jeprof"
fi
${savePath ? `echo "${RAM_AUDIT_JSON_MARK}"\ncat "$state/ram-audit.json"\n` : ""}`;
  const r = spawnSync("bun", ["tools/vps.ts", "exec", "-"], { input: script, encoding: "utf8" });
  if (r.status !== 0) {
    console.error(r.stderr || r.stdout);
    process.exit(r.status ?? 1);
  }
  const { report, json } = splitAuditOutput(r.stdout);
  console.log(report);
  if (savePath && json !== null) writeFileSync(savePath, json);
  if (r.stdout.includes("===JEPROF_READY===")) {
    // Run symbolizer directly on the VPS where /srv/ark/ShooterGameServer.map lives
    const py = `
python3 - "${testmap}" "${topN}" << 'PY'
import sys, re, bisect, math
tm = sys.argv[1]
topn = int(sys.argv[2])
jeprof_path = f"/srv/ark/testmaps/{tm}/state/ram-audit.jeprof"
map_path = "/srv/ark/ShooterGameServer.map"

starts, ends, names = [], [], []
with open(map_path) as f:
    for line in f:
        p = line.strip().split(None, 2)
        if len(p) == 3:
            s = int(p[0], 16)
            sz = max(int(p[1], 16), 1)
            starts.append(s); ends.append(s + sz); names.append(p[2])

def sym(addr):
    if 0x400000 <= addr < 0x6000000:
        i = bisect.bisect_right(starts, addr) - 1
        if i >= 0 and addr < ends[i]:
            return f"{names[i]}+0x{addr - starts[i]:x}"
        return f"exe_0x{addr:x}"
    return f"so_0x{addr:x}"

sample_period = 131072
stacks = []
cur_addrs = None
with open(jeprof_path) as f:
    for line in f:
        if line.startswith("heap_v2/"):
            sample_period = int(line.strip().split("/")[1])
            continue
        if line.startswith("MAPPED_LIBRARIES:"): break
        if line.startswith("@ "):
            cur_addrs = [int(x, 16) for x in line[2:].strip().split()]
        elif cur_addrs is not None:
            m = re.match(r"\\s*t\\*:\\s+(\\d+):\\s+(\\d+)\\s+\\[\\s*(\\d+):\\s+(\\d+)", line)
            if m:
                co, cb = int(m.group(1)), int(m.group(2))
                if co > 0 and cb > 0:
                    avg = cb / co
                    prob = -math.expm1(-avg / sample_period)
                    est_b = cb / prob if prob > 1e-12 else cb
                    est_o = co / prob if prob > 1e-12 else co
                    stacks.append((est_b, est_o, cur_addrs))
                cur_addrs = None

total = sum(x[0] for x in stacks)
stacks.sort(reverse=True)
mb = lambda b: b / (1024*1024)
print(f"\\n=== jemalloc scaled live heap profile (period={sample_period}): {mb(total):.1f} MB ({len(stacks)} stacks) ===")

SKIP_RE = re.compile(r"^(so_0x|exe_0x1b54|exe_0xebc2c|exe_0xebc2e|FMalloc|FMemory|operator new|physx::shdfnd::BroadcastingAllocator|physx::shdfnd::NonTrackingAllocator|physx::shdfnd::ReflectionAllocator|physx::shdfnd::VirtualAllocator|physx::shdfnd::Array<|TArray<|FHeapAllocator|TSized)")
buckets = {}
owners = {}
for b, o, addrs in stacks:
    fs = [sym(a) for a in addrs]
    joined = " | ".join(fs)
    if re.search(r"physx|Px|BodySetup|PhysScene|Collision|Convex|TriangleMesh|HeightField|Landscape|AABBPruner|PruningPool|BroadPhase|ElementSim", joined, re.I): bk = "PhysX/Collision/Landscape"
    elif re.search(r"AnimSequence|AnimCompress|Animation|Skeleton|SkeletalMesh|AnimInstance", joined, re.I): bk = "Animation/Skeletal"
    elif re.search(r"StaticAllocateObject|StaticConstructObject|FUObjectArray|GUObject|UObjectBase|ConstructObject", joined, re.I): bk = "UObject/Structs"
    elif re.search(r"LinkerLoad|FLinker|Package|ExportMap|ImportMap|SerializeNameMap|AsyncPackage", joined, re.I): bk = "LinkerLoad/Package"
    elif re.search(r"Recast|Detour|NavMesh|NavOctree|Navigation", joined, re.I): bk = "NavMesh/Navigation"
    elif re.search(r"StaticMesh|InstancedStaticMesh|Foliage|ClusterTree", joined, re.I): bk = "StaticMesh/ISM/Foliage"
    elif re.search(r"FName|NameEntry", joined, re.I): bk = "FNamePool"
    elif re.search(r"Texture|Material|Sound|Particle|Shader", joined, re.I): bk = "ClientOnly(Tex/Mat/Snd/FX)"
    elif re.search(r"Blueprint|UStruct|UFunction|UProperty|SerializeExpr", joined, re.I): bk = "Blueprint/Reflection"
    else: bk = "Other/Engine"
    buckets[bk] = buckets.get(bk, 0) + b

    key = next((f.split("+")[0] for f in fs if not SKIP_RE.match(f)), fs[0] if fs else "?")
    clean_fs = [f for f in fs if not f.startswith("so_0x")][:7]
    if key in owners:
        owners[key][0] += b; owners[key][1] += o
    else:
        owners[key] = [b, o, " <- ".join(clean_fs)]

print("\\nBy subsystem bucket (100% of scaled live heap):")
for k, v in sorted(buckets.items(), key=lambda x: -x[1]):
    print(f"  {k:28s} {mb(v):8.1f} MB ({v*100/max(total,1):5.1f}%)")

print(f"\\nTop {topn} allocation owners:")
for k, (b, o, st) in sorted(owners.items(), key=lambda x: -x[1][0])[:topn]:
    print(f"  {mb(b):7.1f} MB ({b*100/max(total,1):5.1f}%, ~{int(o):7d} objs)  {k}")
    print(f"      {st}")
PY
`;
    const pr = spawnSync("bun", ["tools/vps.ts", "exec", "-"], { input: py, encoding: "utf8" });
    console.log(pr.stdout);
    if (pr.stderr) console.error(pr.stderr);
  }
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  if (args.length === 0) {
    console.error("Usage: bun tools/ram-audit.ts <testmap> [--top 35] [--save out.json]");
    process.exit(1);
  }
  if (args[0] === "parse-jeprof") {
    const file = args[1];
    const mapIdx = args.indexOf("--map");
    const mapPath = mapIdx >= 0 ? args[mapIdx + 1] : "/srv/ark/ShooterGameServer.map";
    const topIdx = args.indexOf("--top");
    const topN = topIdx >= 0 ? Number(args[topIdx + 1]) : 40;
    printJeprofSummary(readFileSync(file, "utf8"), mapPath, topN);
  } else {
    const tm = args[0];
    const topIdx = args.indexOf("--top");
    const topN = topIdx >= 0 ? Number(args[topIdx + 1]) : 35;
    const saveIdx = args.indexOf("--save");
    const savePath = saveIdx >= 0 ? args[saveIdx + 1] : undefined;
    runRemoteAudit(tm, topN, savePath);
  }
}
