// Names and groups the stacks arkfix's game-thread sampler writes (`tick-profile.stacks`, crates/arkfix/src/bootprof.rs)
// into server subsystems, for `openark vps profile`. Pure: the runner (profile.ts) feeds it files from the box.
//
// Frames come labelled `exe:0x<addr>` (the stripped Linux ShooterGameServer), `lib!symbol` or `lib+0x<off>`.
// Exe addresses are named from /srv/ark/ShooterGameServer.map (symxfer: Windows PDB names matched onto the
// Linux binary, `start size name`) plus the exe's own exports (PhysX, OpenSSL, ICU by name).

export interface Sym { start: number; end: number; name: string }

/** `start size name` lines (hex start/size, the perf map format) and `nm -D -C -S` lines, sorted by start. */
export function loadSyms(mapText: string, nmText = ""): Sym[] {
  const out: Sym[] = [];
  for (const line of mapText.split(/\r?\n/)) {
    const m = /^([0-9a-fA-F]+) ([0-9a-fA-F]+) (.+)$/.exec(line.trim());
    if (m) out.push({ start: parseInt(m[1]!, 16), end: parseInt(m[1]!, 16) + Math.max(parseInt(m[2]!, 16), 1), name: m[3]! });
  }
  // nm -D -C -S --defined-only: `addr size T name@@UE4`; only code.
  for (const line of nmText.split(/\r?\n/)) {
    const m = /^([0-9a-fA-F]+) ([0-9a-fA-F]+) [TtWw] (.+)$/.exec(line.trim());
    if (m) out.push({ start: parseInt(m[1]!, 16), end: parseInt(m[1]!, 16) + Math.max(parseInt(m[2]!, 16), 1), name: m[3]!.replace(/@@?\w+$/, "") });
  }
  out.sort((a, b) => a.start - b.start || b.end - a.end);
  // Keep the first symbol at each start (map names win over exports at the same address).
  return out.filter((s, i) => i === 0 || s.start !== out[i - 1]!.start);
}

export function lookup(syms: Sym[], addr: number): Sym | undefined {
  let lo = 0;
  let hi = syms.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >>> 1;
    const s = syms[mid]!;
    if (addr < s.start) hi = mid - 1;
    else if (addr >= s.end) lo = mid + 1;
    else return s;
  }
  return undefined;
}

/** One frame label -> a function name, or `?exe` / `?<lib>` when nothing names it. `libs` names
 *  `lib+0x<off>` frames of our own libraries (addr2line on the box, see profile.ts). */
export function frameName(label: string, syms: Sym[], libs: Record<string, string> = {}): string {
  const exe = /^exe:0x([0-9a-f]+)$/.exec(label);
  if (exe) return lookup(syms, parseInt(exe[1]!, 16))?.name ?? "?exe";
  const lib = /^([^!+]+)!(.+)$/.exec(label);
  if (lib) return `${libName(lib[1]!)}!${lib[2]}`;
  const off = /^([^!+]+)\+0x[0-9a-f]+$/.exec(label);
  if (off) return libs[label] ? `${libName(off[1]!)}!${libs[label]}` : `?${libName(off[1]!)}`;
  return `?${label}`;
}

/** The server loads livemods as a private per-load copy (`arkfix-livemods-<pid>-<stamp>.so`). */
const libName = (lib: string) => (lib.startsWith("arkfix-livemods-") ? "liblivemods.so" : lib);

/** A server subsystem and the function names that are its work. Order matters: the first rule that
 *  matches a frame names it. */
export interface Rule { id: string; label: string; re: RegExp; owner: boolean }

const r = (id: string, label: string, owner: boolean, re: RegExp): Rule => ({ id, label, re, owner });

/** Every rule, most specific first. `owner` rules are game features (what the work is for); the rest
 *  are plumbing a feature calls into (allocator, containers) or that calls features (tick dispatch). */
export const RULES: Rule[] = [
  // arkfix's own hooks sit in the call chain (each replaced an engine function and calls on): a hook
  // frame counts as the subsystem it replaced, so its stack is owned by that work, not by "arkfix".
  r("tick", "tick dispatch (FTickTaskManager, task graph)", false, /^libarkfix[^!]*!arkfix::(tick_exec|tick_lists|gt_cell|census)::/),
  r("timers", "timers (FTimerManager)", true, /^libarkfix[^!]*!arkfix::stasis_timers::/),
  r("physx", "PhysX (sim, scene queries, broadphase)", true, /^libarkfix[^!]*!arkfix::(physx|cpu_wave10::px_|cpu_wave12::phys_|platform::during_physx)/),
  r("gamemode", "game mode, game state, day cycle, world settings", true, /^libarkfix[^!]*!arkfix::(game_mode_tick|cpu_wave1[479]::|cpu_wave23::fast_update_cpu|platform::fast_check_repop|unstasis::)/),
  r("alloc", "allocator (malloc/free, FMemory)", false, /^libarkfix[^!]*!arkfix::ram::malloc_opt::/),
  r("collision", "collision queries (UE: sweeps, overlaps, traces)", true, /^libarkfix[^!]*!arkfix::cpu_wave23::fast_(update_physics_volume|check_underwater|check_point)/),
  r("livemods", "livemods itself", false, /^libarkfix[^!]*!arkfix::hotswap::host_tick_livemods|^(\?)?liblivemods/),
  r("syscall", "kernel calls (gettid, futex, sleep, sockets, files)", false, /^(lib(c|pthread)[^!]*!)?(__)?(nanosleep|clock_nanosleep|futex|pthread_cond_\w+|pthread_mutex_\w+|sched_yield|epoll_\w+|poll|select|recvmmsg|recvfrom|sendmmsg|sendto|recv|send|syscall|open64|read|write|close|fstat\w*|stat\w*|access|fopen64|getrusage|clock_gettime)$/),
  r("alloc", "allocator (malloc/free, FMemory)", false, /(^|!)(je_\w+|malloc|free|calloc|realloc|posix_memalign|operator new|operator delete)|FMalloc|FMemory::|TSizedHeapAllocator|FDefaultAllocator|FHeapAllocator/),
  r("memcpy", "memcpy/memset/strings (libc)", false, /^lib[cm][^!]*!.*(mem(cpy|move|set|cmp|chr)|str\w+|wcs\w+|__\w*(memcpy|memset|memmove)\w*)/),
  r("physx", "PhysX (sim, scene queries, broadphase)", true, /^physx::|^Px[A-Z]|^Sq::|^Gu::|^Sc::|^Cm::|^Dy::|^Bp::|^Pxs|^NpScene|^NpShape|^NpRigid|DefaultCpuDispatcher/),
  r("collision", "collision queries (UE: sweeps, overlaps, traces)", true, /UWorld::(Sweep|Overlap|LineTrace|ComponentOverlap|ComponentSweep|Geom)|GeomSweep|GeomOverlap|RaycastSingle|RaycastMulti|RaycastTest|FPhysXQueryFilter|FCollisionQueryParams|UPrimitiveComponent::(Sweep|Overlap|LineTrace|ComponentOverlap)|FBodyInstance::(Sweep|Overlap|LineTrace)|ConvertQueryImpactHit|ConvertTraceResults|UpdateOverlaps|IsOverlappingActor|GetOverlapping/),
  r("physics", "physics scene stepping (UE side)", true, /FPhysScene|FPhysXSimEventCallback|FBodyInstance|UBodySetup|FPhysicsAssetInstance|FConstraintInstance|UPhysicsHandle|SyncComponentsToBodies/),
  r("movement", "character movement", true, /CharacterMovement|PawnMovement|UMovementComponent|ProjectileMovement|UPrimalCharacterMovement|FindFloor|ComputeFloorDist|MoveAlongFloor|PhysWalking|PhysFalling|PhysFlying|PhysSwimming|PhysCustom|StepUp|SafeMoveUpdatedComponent|SlideAlongSurface|FRepMovement/),
  r("anim", "animation (anim graphs, bone transforms, notifies)", true, /UAnim|FAnim|AnimNotify|AnimMontage|USkeletalMeshComponent|USkinnedMeshComponent|BlendSpace|RefreshBoneTransforms|FillSpaceBases|TickPose|FBoneContainer|FA2|FCompactPose|UPoseAsset|ApplyRootMotion|RootMotion/),
  r("ai", "AI and navigation (controllers, behavior trees, paths, navmesh)", true, /UBehaviorTree|UBT[A-Z]|UBlackboard|AIController|UPathFollowing|UNavigation|NavigationSystem|RecastNavMesh|FPImplRecast|^dt[A-Z]|dtNavMesh|dtCrowd|UAIPerception|UPawnSensing|FNavigation|UEnvQuery|NavMesh|ANavigationData/),
  r("bpvm", "Blueprint VM (ProcessEvent, script bytecode)", true, /UObject::ProcessEvent|UObject::ProcessInternal|FFrame::|UObject::exec\w+|UFunction::Invoke|ProcessLocalScriptFunction|ProcessContextOpcode|UObject::CallFunction|CallFunctionByNameWithArguments|UKismet\w+::exec|UObject::Call/),
  r("net", "networking and replication", true, /UNetDriver|UNetConnection|UChannel|UActorChannel|UControlChannel|UVoiceChannel|FRepLayout|FObjectReplicator|FRepState|UPackageMap|FNetGUIDCache|FBitWriter|FBitReader|FNetBitWriter|FNetBitReader|FOutBunch|FInBunch|UIpNetDriver|UIpConnection|ReplicateActor|IsNetRelevantFor|NetworkObject|FNetworkGUID|UNetReplicationGraph|SendBunch|ReceivedPacket|FPacketSimulation|ark_net_fast/),
  r("gc", "garbage collection and object destruction", true, /CollectGarbage|IncrementalPurgeGarbage|FArchiveRealtimeGC|ReachabilityAnalysis|ConditionalBeginDestroy|ConditionalFinishDestroy|FGCReferenceTokenStream|FGCCollector|UObject::BeginDestroy|UObject::FinishDestroy|MarkPendingKill|FReferenceCollector/),
  r("timers", "timers (FTimerManager)", true, /FTimerManager|FTimerData|FTimerUnifiedDelegate/),
  r("stasis", "stasis checks (who is near a player)", true, /[Ss]tasis/),
  r("buffs", "buffs", true, /APrimalBuff/),
  r("items", "inventory, items, crafting", true, /UPrimalInventoryComponent|UPrimalItem|Craft|Engram/),
  r("spawn", "spawning and repopulation", true, /NPCZoneManager|NPCSpawn|Repopulat|SpawnActor|SpawnDino|ANPCZoneVolume/),
  r("structures", "structures", true, /APrimalStructure/),
  r("dino", "dino and character logic (C++)", true, /APrimalDinoCharacter|APrimalCharacter|AShooterCharacter|ACharacter::|APawn::|APrimalRaft|APrimalDinoAIController/),
  r("transform", "component transforms and bounds", true, /USceneComponent|UPrimitiveComponent::(MoveComponent|UpdateBounds|UpdatePhysicsVolume|SendPhysicsTransform|OnUpdateTransform)|UpdateComponentToWorld|UpdateChildTransforms|PropagateTransformUpdate|SetWorldLocation|SetRelativeLocation|SetWorldRotation|SetWorldTransform|FTransform::|FMatrix::|FQuat::/),
  r("gamemode", "game mode, game state, day cycle, world settings", true, /AShooterGameMode|AShooterGameState|ADayCycleManager|AWorldSettings|AGameMode|AGameState|AShooterGameSession|URCONServer|AMatineeActor/),
  r("tick", "tick dispatch (FTickTaskManager, task graph)", false, /FTickTaskManager|FTickTaskLevel|FTickFunction|FActorTickFunction|FActorComponentTickFunction|TGraphTask|FTaskGraph|FGraphEvent|FTickTaskSequencer|AActor::TickActor|UActorComponent::TickComponent|AActor::Tick$|ConditionalTickComponent/),
  r("loading", "package loading and serialization", false, /FArchive|::Serialize|FLinkerLoad|ULinker|LoadPackage|AsyncLoading|FAsyncPackage|StaticLoadObject|FPackage/),
  r("uobject", "UObject lookups, names, strings, containers", false, /FName|StaticFindObject|FindObject|UClass::|UStruct::|UObjectBase|FUObjectArray|GetFullName|GetPathName|FString|FCString|TCString|TArray|TSet|TMap|THashTable|TSparseArray|FScriptArray|IsA\b|UProperty|UStructProperty|UArrayProperty/),
  r("world", "world, levels, octrees", false, /UWorld::|ULevel::|FOctree|TOctree|FHashGrid|ULevelStreaming|AActor::|UActorComponent::/),
  r("engine", "engine loop and platform", false, /FEngineLoop|FUnixPlatform|FLinuxPlatform|FPlatform|UGameEngine::|UEngine::|FCoreDelegates|FTicker|FRunnable|FEvent|FThreadStats|FStats|FOutputDevice|FMessageBus|OnlineAsync|FHttp/),
  r("arkfix", "arkfix itself", false, /^(\?)?libarkfix/),
];

export const OTHER_NAMED = "other-named";
export const UNNAMED = "unnamed";

/** The first rule a function name matches, or undefined. */
export function ruleOf(name: string): Rule | undefined {
  if (name.startsWith("?") && !/^\?lib(arkfix|livemods)/.test(name)) return undefined;
  return RULES.find((x) => x.re.test(name));
}

export interface Split { work: string; owner: string }

/** `work`: the subsystem of the innermost frame any rule names (what the CPU was doing). `owner`: the
 *  outermost game feature on the stack (what it was doing it for); frames are leaf first. A stack no
 *  rule names is `other-named` when some frame has a name, else `unnamed`. */
export function classify(names: string[]): Split {
  const rules = names.map(ruleOf);
  const work = rules.find(Boolean)?.id;
  let owner: string | undefined;
  for (let i = rules.length - 1; i >= 0; i--) {
    if (rules[i]?.owner) {
      owner = rules[i]!.id;
      break;
    }
  }
  const fallback = names.some((n) => !n.startsWith("?")) ? OTHER_NAMED : UNNAMED;
  return { work: work ?? fallback, owner: owner ?? work ?? fallback };
}

/** `count frame;frame;...` lines, leaf first (bootprof.rs fold_stacks). */
export function parseStacks(text: string): { count: number; frames: string[] }[] {
  const out: { count: number; frames: string[] }[] = [];
  for (const line of text.split(/\r?\n/)) {
    const m = /^(\d+) (.+)$/.exec(line.trim());
    if (m) out.push({ count: Number(m[1]), frames: m[2]!.split(";") });
  }
  return out;
}

/** `tick_profile wall_s=.. hz=.. samples=.. on_cpu=.. gt_cpu_ms=..` header of tick-profile.txt. */
export function parseProfileHeader(text: string): { wall_s: number; hz: number; samples: number; on_cpu: number; gt_cpu_ms: number } | null {
  const m = /^tick_profile wall_s=([\d.]+) hz=(\d+) samples=(\d+) on_cpu=(\d+) gt_cpu_ms=([\d.]+)/m.exec(text);
  return m ? { wall_s: Number(m[1]), hz: Number(m[2]), samples: Number(m[3]), on_cpu: Number(m[4]), gt_cpu_ms: Number(m[5]) } : null;
}

export interface Row { id: string; label: string; samples: number; share: number; cpu_s: number; top: [string, number][] }

export interface Breakdown { samples: number; gt_cpu_s: number; work: Row[]; owner: Row[] }

const labelOf = (id: string) => RULES.find((x) => x.id === id)?.label ?? (id === UNNAMED ? "frames nothing names" : "named, no rule yet");

/** Game-thread CPU-seconds by subsystem: each sample's share of `gt_cpu_s`, both views, with the
 *  hottest function names inside each row (leaf frame for `work`, the owner frame for `owner`). */
export function breakdown(stacks: { count: number; frames: string[] }[], syms: Sym[], gtCpuS: number, topN = 4, libs: Record<string, string> = {}): Breakdown {
  const total = stacks.reduce((a, s) => a + s.count, 0);
  const work = new Map<string, { n: number; fns: Map<string, number> }>();
  const owner = new Map<string, { n: number; fns: Map<string, number> }>();
  const add = (m: typeof work, id: string, fn: string, n: number) => {
    const e = m.get(id) ?? { n: 0, fns: new Map() };
    e.n += n;
    e.fns.set(fn, (e.fns.get(fn) ?? 0) + n);
    m.set(id, e);
  };
  for (const s of stacks) {
    const names = s.frames.map((f) => frameName(f, syms, libs));
    const c = classify(names);
    const leaf = names.find((n) => ruleOf(n)?.id === c.work) ?? names[0] ?? "?";
    let ownerFn = names[0] ?? "?";
    for (let i = names.length - 1; i >= 0; i--) if (ruleOf(names[i]!)?.id === c.owner) { ownerFn = names[i]!; break; }
    add(work, c.work, leaf, s.count);
    add(owner, c.owner, ownerFn, s.count);
  }
  const rows = (m: typeof work): Row[] =>
    [...m.entries()]
      .map(([id, e]) => ({
        id,
        label: labelOf(id),
        samples: e.n,
        share: total ? e.n / total : 0,
        cpu_s: total ? (e.n / total) * gtCpuS : 0,
        top: [...e.fns.entries()].sort((a, b) => b[1] - a[1]).slice(0, topN),
      }))
      .sort((a, b) => b.samples - a.samples);
  return { samples: total, gt_cpu_s: gtCpuS, work: rows(work), owner: rows(owner) };
}

/** `THR <phase> <side> <tid> <utime> <stime> <comm>` lines -> CPU-seconds per thread name between two phases. */
export function threadCpu(text: string, side: string, from: string, to: string, hz: number): { name: string; threads: number; cpu_s: number }[] {
  const snap = (phase: string) => {
    const m = new Map<string, { comm: string; ticks: number }>();
    for (const x of text.matchAll(/^THR (\w+) ([A-Z]) (\d+) (\d+) (\d+) (.*)$/gm)) {
      if (x[1] === phase && x[2] === side) m.set(x[3]!, { comm: x[6]!.trim(), ticks: Number(x[4]) + Number(x[5]) });
    }
    return m;
  };
  const a = snap(from);
  const b = snap(to);
  const byName = new Map<string, { threads: number; ticks: number }>();
  for (const [tid, e] of b) {
    const d = e.ticks - (a.get(tid)?.ticks ?? 0);
    // Threads named by number (`PoolThread 3`) group under one name.
    const name = e.comm.replace(/\s*\d+$/, "").replace(/\d+$/, "#") || "?";
    const g = byName.get(name) ?? { threads: 0, ticks: 0 };
    g.threads += 1;
    g.ticks += Math.max(0, d);
    byName.set(name, g);
  }
  return [...byName.entries()].map(([name, g]) => ({ name, threads: g.threads, cpu_s: g.ticks / hz })).sort((x, y) => y.cpu_s - x.cpu_s);
}

/** Asm stubs in our libraries (`global_asm!` labels such as `arkfix_px_walk_added`) have an ELF
 *  symbol but no debug info, so addr2line names their frames after a neighbouring Rust function
 *  (Stage 107: 0.51 s of `read_exact_at` on a game thread were the PhysX bitmap stubs). From
 *  `nm --defined-only -n` text: each offset whose nearest preceding code symbol is unmangled
 *  (not `_R`/`_Z`) gets that symbol's name. */
export function asmLabels(nmText: string, offsets: Map<string, string>): Record<string, string> {
  const syms = nmText
    .split(/\r?\n/)
    .map((l) => /^([0-9a-f]+) [tT] (\S+)$/.exec(l.trim()))
    .filter((m): m is RegExpExecArray => !!m)
    .map((m) => ({ at: parseInt(m[1]!, 16), name: m[2]! }))
    .sort((a, b) => a.at - b.at);
  const out: Record<string, string> = {};
  for (const [label, off] of offsets) {
    const a = parseInt(off, 16);
    let lo = 0;
    let hi = syms.length - 1;
    let best = -1;
    while (lo <= hi) {
      const mid = (lo + hi) >>> 1;
      if (syms[mid]!.at <= a) {
        best = mid;
        lo = mid + 1;
      } else hi = mid - 1;
    }
    const s = best >= 0 ? syms[best]! : undefined;
    if (s && !/^_[RZ]/.test(s.name)) out[label] = s.name;
  }
  return out;
}

/** How `fnTable` counts a sample: every distinct function on its stack (`incl`), its leaf (`self`),
 *  for stacks through `under`, the `depth` named frames below its outermost match (`under`), or,
 *  for leaves inside a function matching `addr`, the instruction address (`addr`: which loop of a
 *  function holds its self time, e.g. the inlined `BitMap::findLast` scans in PhysX's AABB manager). */
export type FnMode =
  | { mode: "incl" }
  | { mode: "self" }
  | { mode: "under"; re: RegExp; depth: number }
  | { mode: "callers"; re: RegExp; depth: number }
  | { mode: "addr"; re: RegExp };

/** Function-level CPU-seconds from a run's stacks (the `openark vps profile fns` view): what a
 *  subsystem row hides, e.g. which callees fill `FTimerManager::Tick`. Unnamed exe frames keep their
 *  raw `exe:0x..` label so a function the symbol map lacks still shows where it is. */
export function fnTable(stacks: { count: number; frames: string[] }[], syms: Sym[], gtCpuS: number, how: FnMode, libs: Record<string, string> = {}): { name: string; samples: number; cpu_s: number; share: number }[] {
  const total = stacks.reduce((a, s) => a + s.count, 0);
  const m = new Map<string, number>();
  const add = (k: string, n: number) => m.set(k, (m.get(k) ?? 0) + n);
  for (const s of stacks) {
    const names = s.frames.map((f, i) => {
      const n = frameName(f, syms, libs);
      return n === "?exe" ? s.frames[i]! : n;
    });
    if (how.mode === "incl") for (const n of new Set(names)) add(n, s.count);
    else if (how.mode === "self") add(names[0] ?? "?", s.count);
    else if (how.mode === "addr") {
      const a = /^exe:0x([0-9a-f]+)$/.exec(s.frames[0] ?? "");
      const sym = a ? lookup(syms, parseInt(a[1]!, 16)) : undefined;
      if (a && sym && how.re.test(sym.name)) add(`${sym.name}+0x${(parseInt(a[1]!, 16) - sym.start).toString(16)} (0x${a[1]})`, s.count);
    } else if (how.mode === "callers") {
      // Who calls it: the `depth` named frames above its innermost match, outermost first.
      const i = names.findIndex((n) => how.re.test(n));
      if (i < 0) continue;
      add(names.slice(i + 1).filter((n) => !n.startsWith("exe:") && !n.startsWith("?")).slice(0, how.depth).reverse().join(" > ") || "(root)", s.count);
    } else {
      let i = -1;
      for (let k = names.length - 1; k >= 0; k--) if (how.re.test(names[k]!)) { i = k; break; }
      if (i < 0) continue;
      add(names.slice(Math.max(0, i - how.depth), i).reverse().join(" > ") || "(self)", s.count);
    }
  }
  return [...m.entries()]
    .map(([name, n]) => ({ name, samples: n, cpu_s: total ? (n / total) * gtCpuS : 0, share: total ? n / total : 0 }))
    .sort((a, b) => b.samples - a.samples);
}

/** A fixed-width table: one row per subsystem with CPU-seconds, % of one core over the window, and share. */
export function formatRows(rows: Row[], windowS: number, max = 30): string {
  const lines = rows.slice(0, max).map((x) => {
    const pct = windowS > 0 ? (x.cpu_s / windowS) * 100 : 0;
    const top = x.top.map(([n, c]) => `${n.replace(/\(.*$/, "").slice(0, 60)} ${Math.round((c / Math.max(1, x.samples)) * 100)}%`).join(", ");
    return `  ${x.id.padEnd(12)} ${x.cpu_s.toFixed(2).padStart(7)} s ${pct.toFixed(2).padStart(6)}% core ${(x.share * 100).toFixed(1).padStart(5)}%  ${top}`;
  });
  return lines.join("\n");
}
