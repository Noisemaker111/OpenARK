"""What each of the functions inside a running effect leaves behind: every module's `Spawn` and `Update`, and every step an emitter
takes in a tick. The effects are played as in `particle_questions.py`, and ARK's functions run as they are; as one ends, all it could
have changed is summed: the particle it was given, or every particle of its emitter and the emitter's clock. A function is asked in
the effects of the game that have least else in them, so that one part still missing in ours hides no other."""
import collections
import re
import struct

from ask import family
from particle_questions import EFFECTS, EMITTER, EYE, LIST, PLACE, SECONDS, SEED, SIZE, STEP, TAKEN, TURN, add

# In how many effects a function is asked, and how many are tried for one ARK calls it in.
EFFECTS_EACH, TRIED = 5, 40
MODULE = re.compile(r"U(ParticleModule\w+)::(Spawn|SpawnEx|Update|FinalUpdate)")
STEPS = re.compile(r"(FParticleEmitterInstance|FParticleMeshEmitterInstance)::(Tick|Tick_\w+|KillParticles|ResetParticleParameters|UpdateBoundingBox|UpdateOrbitData|UpdateTransforms|"
                   r"SetupEmitterDuration|Spawn|SpawnParticles|PostSpawn|GetCurrentBurstRateOffset|Resize|Init|InitParameters)")
# What ours has no step of its own for.
WITHOUT = re.compile("Tick_MaterialOverrides|Tick_ModulePostUpdate")
# An effect with these in it is asked for them alone: other emitters than of sprites and meshes, and parts that need others.
APART = re.compile("TypeData(?!Mesh)|Beam|Trail|Event|BoneSocket|Skel|LocationEmitter|LocationDirect|Collision|VectorField")


class Steps:
    """Listens to ARK's functions while effects play."""

    def __init__(self, a, wanted):
        self.a, self.said, self.unheard, self.kinds = a, [], {}, {}
        # A tick that starts over takes back what was heard of it.
        a.notes.append(self.said)
        of = collections.defaultdict(list)
        for name in wanted:
            # Two that do the same are one in the program: whose it is, the object it is called for says.
            of[a.rva(name)].append(name)
        for names in of.values():
            try:
                a.hear(names[0], *self._ears(names))
            except KeyError as e:
                for n in names:
                    self.unheard[n] = str(e).strip("'\"")

    def _ears(self, names):
        a, (_, what) = self.a, names[0].split("::")
        module = MODULE.fullmatch(names[0])

        def ask(a):
            if not module:
                return a.arg(0), 0, names[0]
            kind = self.kinds.get(a.arg(0), "")
            # The nearest class above the module's own that has the function.
            mine = next((n for n in names if n.split("::")[0][1:] == kind), names[0] if len(names) == 1 else next((n for n in names if kind.startswith(n.split("::")[0][1:])), names[0]))
            return a.arg(1), {"Spawn": a.arg(4), "SpawnEx": a.arg(5)}.get(what, 0), mine

        def heard(asked, number, word):
            owner, particle, name = asked
            stride = a.get(owner, EMITTER, "ParticleStride")
            left = struct.unpack(f"<{stride // 4}I", a.read(particle, stride)) if particle else tuple(self._emitter(owner, stride))
            self.said.append((name, left))
        return ask, heard

    def _emitter(self, at, stride):
        a = self.a
        count = a.get(at, EMITTER, "ActiveParticles")
        yield count
        for clock in ("SecondsSinceCreation", "EmitterTime"):
            yield struct.unpack("<I", struct.pack("<f", a.get(at, EMITTER, clock)))[0]
        yield a.get(at, EMITTER, "LoopCount") & 0xFFFFFFFF
        yield a.get(at, EMITTER, "ParticleCounter") & 0xFFFFFFFF
        data = a.get(at, EMITTER, "ParticleData")
        if count and data:
            for i in struct.unpack(f"<{count}H", a.read(a.get(at, EMITTER, "ParticleIndices"), 2 * count)):
                yield from struct.unpack(f"<{stride // 4}I", a.read(data + i * stride, stride))

    def play(self, templates, world, dumped):
        import particle_objects as P
        a = self.a
        effect = P.Effect(a, templates, dumped)
        self.kinds = {at: e["class"] for at, e in zip(effect.at, effect.exports) if at}
        P.roll(a, SEED)
        P.load(a, effect)
        world.seen_from(EYE)
        P.roll(a, SEED)
        self.said.clear()
        component = world.play(templates, effect, PLACE, TURN, SIZE)
        for n in range(TAKEN[-1]):
            world.stand(component, [p + s * n for p, s in zip(PLACE, STEP)], TURN, SIZE)
            world.tick(component, SECONDS)
            if not world.going(component):
                break
        sums = {}
        for name, left in self.said:
            count, total = sums.get(name, (0, 0x811C9DC5))
            sums[name] = count + 1, add(total, left)
        return sums


@family("steps")
def steps(a, sheet):
    import particle_objects as P
    if not EFFECTS.exists():
        raise SystemExit("bash tools/effect-files.sh fetches the effects first")
    text = LIST.read_text()
    listed = [n for n in re.findall(r"^particles\t(\S+)\t\t", text, re.M) if (MODULE.fullmatch(n) or STEPS.fullmatch(n)) and not WITHOUT.search(n)]
    names = [m[1] for m in re.finditer(r"^particle system\t(/\S+) \(", text, re.M)]
    files = [EFFECTS / (re.sub("^/Engine/", "Engine/Content/", re.sub("^/Game/", "ShooterGame/Content/", n)) + ".uasset") for n in names]
    P.answer_engine(a)
    templates, world = P.Templates(a), P.World(a)
    # The effects that have each kind of module, those with least else first.
    having, all_effects = collections.defaultdict(list), {}
    for name, dumped in zip(names, P.read_effects(files)):
        kinds = collections.Counter(e["class"] for e in dumped["exports"] if e["class"].startswith("ParticleModule") and not e["default"])
        rank = len([k for k in kinds if APART.search(k)]), sum(kinds.values()), name
        all_effects[name] = dumped
        for k in kinds:
            having[k].append(rank)
        having[""].append(rank)
    ears = Steps(a, listed)
    for f, why in ears.unheard.items():
        sheet.missed.append(f"%! {f}\t{why}")
    axes = lambda name, by="xyz": " ".join(f"{name}.{x}" for x in by)
    question = f"seed {axes('place')} {axes('turn', 'xyzw')} {axes('size')} {axes('step')} {axes('eye')} seconds"
    played, rows = {}, []

    def play(n):
        if n not in played:
            mark = a.mark()
            try:
                played[n] = ears.play(templates, world, all_effects[n])
            except P.Unanswered as e:
                sheet.missed.append(f"%! {n}\t{str(e).split(' < ')[0]}")
                played[n] = {}
            a.release(mark)
        return played[n]

    for f in listed:
        if f in ears.unheard:
            continue
        m = MODULE.fullmatch(f)
        kinds = [k for k in having if m and (k == m[1] or k == f"{m[1]}_Seeded")] if m else ["ParticleModuleTypeDataMesh"] if "Mesh" in f else [""]
        ranks = sorted(set(r for k in kinds for r in having[k]))
        each = EFFECTS_EACH
        if not m:
            # The simplest of all say little of an emitter: evenly through the list there is one of everything.
            each *= 2
            ranks = [r for r in ranks if r[0] == 0]
            ranks = ranks[::max(1, len(ranks) // (2 * each))]
        found = 0
        for *_, n in ranks[:TRIED]:
            if found < each and f in play(n):
                found += 1
                rows.append((f, n, *played[n][f]))
        if found:
            sheet.function(f, question, "calls high low", code=False)
        else:
            sheet.missed.append(f"%! {f}\t{'ARK calls it in none of the effects tried' if ranks else 'no effect of the game has one'}")
    for f, n, count, total in rows:
        sheet.add(f, n, (SEED, *PLACE, *TURN, *SIZE, *STEP, *EYE, SECONDS), (count, total >> 16, total & 0xFFFF))
