"""Asks ARK's own client to play every particle effect of the game, from the effect's own cooked file, and takes down what every
particle is after each tick (`particle_objects.py`, `tools/effect-files.sh`)."""
import multiprocessing
import os
import re
import struct
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

from ask import family

EFFECTS = Path.home() / ".cache/openark/effects"
LIST = Path(__file__).parent.parent / "ark-client-list/stock.tsv"
PLAYS = "UParticleSystemComponent::TickComponent"
EMITTER = "FParticleEmitterInstance"
# Where the effect stands, turned and stretched, how far it goes each tick, where the viewer is and how long a tick is.
PLACE, TURN, SIZE = (100.0, -50.0, 20.0), (0.1825742, 0.3651484, 0.5477226, 0.7302967), (1.5, 0.75, 1.25)
STEP, EYE, SECONDS, SEED = (7.0, 3.0, 1.0), (0.0, 0.0, 300.0), 1 / 30, 1
# After how many ticks the sum over all that came before is taken down.
TAKEN = (1, 3, 8, 15, 22, 30)
# The effect whose turn it is.
NEXT = multiprocessing.Value("i", 0)


def add(total, words):
    """FNV-1a over 32-bit words."""
    for w in words:
        total = (total ^ w) * 16777619 & 0xFFFFFFFF
    return total


def play(a, templates, world, dumped):
    """The numbers of every particle, tick by tick: how many there are, and a sum over all their bits, in ARK's order of them. Of
    an emitter whose particles the graphics card moves: what ARK made of its modules, and all it hands the card each tick."""
    import particle_objects as P
    effect = P.Effect(a, templates, dumped)
    if effect.unread:
        raise P.Unanswered(f"the file says {', '.join(effect.unread)}, which ARK's classes do not have")
    P.roll(a, SEED)
    P.load(a, effect)
    world.seen_from(EYE)
    P.roll(a, SEED)
    component = world.play(templates, effect, PLACE, TURN, SIZE)
    total, out, going = 0x811C9DC5, [], True
    for k, at in enumerate(world.emitters(component)):
        if at and P.on_card(a, at):
            total = add(total, (k, *P.built(a, at)))
    for n in range(TAKEN[-1]):
        alive = 0
        if going:
            world.stand(component, [p + s * n for p, s in zip(PLACE, STEP)], TURN, SIZE)
            world.tick(component, SECONDS)
            going = world.going(component)
        for k, at in enumerate(world.emitters(component) if going else ()):
            if not at:
                continue
            if P.on_card(a, at):
                count = a.get(at, EMITTER, "ActiveParticles")
                alive += count
                total = add(total, (n, k, count, *P.handed(a, at)))
                continue
            count, stride = a.get(at, EMITTER, "ActiveParticles"), a.get(at, EMITTER, "ParticleStride")
            alive += count
            total = add(total, (n, k, count, stride // 4))
            if count:
                data = a.get(at, EMITTER, "ParticleData")
                for i in struct.unpack(f"<{count}H", a.read(a.get(at, EMITTER, "ParticleIndices"), 2 * count)):
                    total = add(total, struct.unpack(f"<{stride // 4}I", a.read(data + i * stride, stride)))
        if n + 1 in TAKEN:
            out += [alive, total >> 16, total & 0xFFFF]
    return out


def share(_):
    """One processor's part of the list: it takes the next effect whenever it is done with one, as some take a hundred times
    longer than others."""
    from ark_image import Ark, Unanswered
    import particle_objects as P
    names = [m[1] for m in re.finditer(r"^particle system\t(/\S+) \(", LIST.read_text(), re.M)]
    files = [EFFECTS / (re.sub("^/Engine/", "Engine/Content/", re.sub("^/Game/", "ShooterGame/Content/", n)) + ".uasset") for n in names]
    a = Ark()
    P.answer_engine(a)
    templates, world = P.Templates(a), P.World(a)
    reached = a.watch(PLAYS)
    out = []
    while True:
        with NEXT.get_lock():
            at, NEXT.value = NEXT.value, NEXT.value + 1
        if at >= len(names):
            break
        name, dumped = names[at], next(iter(P.read_effects([files[at]])))
        on_card = any(e["class"] == "ParticleModuleTypeDataGpu" for e in dumped["exports"])
        mark = a.mark()
        try:
            out.append((name, play(a, templates, world, dumped), "", on_card))
        except Unanswered as e:
            out.append((name, [], str(e).split(" < ")[0], on_card))
        a.release(mark)
    return out, reached[0]


@family("effects")
def effects(a, sheet):
    if not EFFECTS.exists():
        raise SystemExit("bash tools/effect-files.sh fetches the effects first")
    axes = lambda name, by="xyz": " ".join(f"{name}.{x}" for x in by)
    sheet.function(PLAYS, f"seed {axes('place')} {axes('turn', 'xyzw')} {axes('size')} {axes('step')} {axes('eye')} seconds", " ".join(f"particles.{t} high.{t} low.{t}" for t in TAKEN))
    # Unlike `multiprocessing.Pool`, this says so when one of its processes dies.
    with ProcessPoolExecutor(os.cpu_count(), multiprocessing.get_context("fork")) as pool:
        for answers, reached in pool.map(share, range(os.cpu_count())):
            sheet.heads[PLAYS][2][0].update(reached)
            for name, numbers, why, on_card in answers:
                if why:
                    sheet.missed.append(f"%! {name}\t{why}")
                    continue
                sheet.add(PLAYS, name, (SEED, *PLACE, *TURN, *SIZE, *STEP, *EYE, SECONDS), numbers)
                # What the graphics card then does with its particles is not asked, so such an effect is not proven whole.
                if not on_card:
                    sheet.proves(PLAYS, name, [name])
    sheet.lines.sort()
    sheet.proofs.sort()
