import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { PROF, floorModel, parseMeasured, profScript, settleScript, smapsScript } from "./floor.ts";

function findBash(): string {
  const inPath = Bun.which("bash");
  if (inPath) return inPath;
  for (const p of ["C:\\Program Files\\Git\\bin\\bash.exe", "C:\\Program Files\\Git\\usr\\bin\\bash.exe"]) {
    if (existsSync(p)) return p;
  }
  return "bash";
}

async function bash(script: string): Promise<{ code: number; out: string }> {
  const p = Bun.spawn([findBash(), "-c", script], { stdout: "pipe", stderr: "pipe" });
  const out = (await new Response(p.stdout).text()) + (await new Response(p.stderr).text());
  return { code: await p.exited, out };
}

describe("openark floor", () => {
  test("heap profiling is added to the testmap's MALLOC_CONF, and the script refuses when no script carries it", () => {
    const s = profScript("floor-x");
    expect(s).toContain("/srv/ark/testmaps/floor-x/run.sh /srv/ark/testmaps/floor-x/run-inner.sh");
    expect(s).toContain(`,${PROF}"/`);
    expect(s).toContain("|| exit 1");
    expect(s.endsWith("systemctl --user restart ark-test-floor-x.service")).toBe(true);
  });

  test("the MALLOC_CONF edit keeps the testmap's own settings and appends profiling", async () => {
    const dir = mkdtempSync(join(tmpdir(), "floor-")).replace(/\\/g, "/");
    const line = 'export MALLOC_CONF="dirty_decay_ms:0,muzzy_decay_ms:0,narenas:2,tcache_max:4096"';
    writeFileSync(`${dir}/run-inner.sh`, `#!/bin/bash\n             ${line}\nexec /usr/bin/stdbuf -oL ./ShooterGameServer x\n`);
    const sed = profScript("t").match(/sed -i '([^']+)'/)![1]!;
    expect((await bash(`sed -i '${sed}' ${dir}/run-inner.sh && grep MALLOC_CONF ${dir}/run-inner.sh`)).out.trim()).toBe(
      `export MALLOC_CONF="dirty_decay_ms:0,muzzy_decay_ms:0,narenas:2,tcache_max:4096,${PROF}"`,
    );
  });

  test("settling ends once six samples sit within 1%", () => {
    const s = settleScript("floor-x", 240);
    expect(s).toContain("ark-test-floor-x.service");
    expect(s).toContain("(mx-mn)*100 <= mx");
    expect(s).toContain("settled no");
    expect(smapsScript("floor-x")).toContain("/proc/$pid/smaps");
  });

  test("the floor model keeps data, rebuilds state tight and adds up to the RSS", () => {
    const audit = [
      "smaps_rollup: Rss=1000.0 MB  Pss=990.0 MB",
      "jemalloc: allocated=850.0 MB  active=900.0 MB  resident=920.0 MB  metadata=10.0 MB",
      "wave2_6: x | live_inspect(skel=1000/1100 wild_stasised_anim=990) | y",
      "wave8_ism_physx: isms=0 | px_scene(static=5000 dynamic=2)",
      "wave6_probe: ism(comps=10 inst=100000 bodies=20000 nocoll=0)",
      "Subsystems: AnimSeq=10 (1.0 MB data) | Script=100 (2.0 MB) | FNames=1",
      "=== jemalloc scaled live heap profile (period=524288): 900.0 MB (10 stacks) ===",
      "    300.0 MB ( 33.3%, ~  1000 objs)  StaticAllocateObject",
      "      StaticAllocateObject+0x14f <- ConstructObject<UBoxComponent>+0x8c <- UWorld::SpawnActor+0x1ac",
      "    200.0 MB ( 22.2%, ~    10 objs)  exe_0x2a2cd66",
      "      exe_0x2a2cd66 <- UAnimSequence::Serialize+0x12a <- FAsyncPackage::PreLoadObjects+0xd6",
      "    100.0 MB ( 11.1%, ~    10 objs)  physx::Gu::HeightField::load",
      "      physx::Gu::HeightField::load+0x29d",
      "    150.0 MB ( 16.7%, ~  9000 objs)  physx::shdfnd::PoolBase<physx::NpShape>::allocateSlab",
      "      physx::NpFactory::createShape+0x193",
      "     50.0 MB (  5.6%, ~     1 objs)  exe_0x1d5bfb6",
      "      exe_0x1d5bfb6 <- UObject::SetLinker+0xb8 <- ULinkerLoad::CreateExport+0x1256",
      "     60.0 MB (  6.7%, ~   100 objs)  exe_0x266dfab",
      "      exe_0x266dfab <- FAsyncPackage::CreateExports+0x2b3",
    ].join("\n");
    const m = parseMeasured(audit, "930000 0 [anon]\n65536 0 exe\n10240 0 lib /x/steamclient.so\n100 0 [stack]\n");
    expect(m).toMatchObject({ rssMb: 1000, residentMb: 920, profileMb: 900, characters: 1000, instances: 100000, bodies: 20000, staticActors: 5000, scriptMb: 2 });
    expect(m.owners).toHaveLength(6);
    const lines = floorModel(m, 10);
    const by = Object.fromEntries(lines.map((l) => [l.kind, l]));
    expect(by.animation!.floorMb).toBe(200);
    expect(by["collision geometry"]!.floorMb).toBe(100);
    expect(by["static collision scene"]!.floorMb).toBeCloseTo((25000 * 64) / 1048576);
    expect(by.objects!.floorMb).toBeCloseTo((1000 * 1536) / 1048576 + 20);
    expect(by.loader!.floorMb).toBe(0);
    expect(by["unclassified owners + the profile's long tail"]!.stockMb).toBe(60 + 40);
    const stock = lines.reduce((s, l) => s + l.stockMb, 0);
    expect(stock).toBeCloseTo((930000 + 65536 + 10240) / 1024, 3); // anon + code, as the RSS has them
  });
});
