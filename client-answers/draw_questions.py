"""Asks ARK's own client to draw every particle effect of the game now and then while it plays (`particle_draw.py`), and takes down a
sum over all it hands the graphics card, and one over the lights."""
import multiprocessing
import os
import re
from concurrent.futures import ProcessPoolExecutor

from ask import family
from particle_questions import EFFECTS, EYE, LIST, PLACE, SECONDS, SEED, SIZE, STEP, TURN, add

DRAWS = "FParticleSystemSceneProxy::GetDynamicMeshElements"
LIGHTS = "FParticleSystemSceneProxy::GatherSimpleLights"
# After which ticks it is drawn. One that shows nothing at any of those is drawn after every tick until it does, up to the last.
DRAWN, LAST = (3, 8, 22), 120
NEXT = multiprocessing.Value("i", 0)


def play(a, templates, world, drawer, dumped):
    """Of each drawing: how many things there are to draw, and a sum over all their numbers. Then the same of the lights."""
    import particle_objects as P
    effect = P.Effect(a, templates, dumped)
    P.roll(a, SEED)
    P.load(a, effect)
    world.seen_from(EYE)
    P.roll(a, SEED)
    component = world.play(templates, effect, PLACE, TURN, SIZE)
    drawn, lit, going = [], [], True

    def picture():
        batches, once, lights = drawer.draw(component, EYE, PLACE) if going else ([], [], [])
        total = add(0x811C9DC5, once)
        for b in batches:
            total = add(total, b)
        light = add(0x811C9DC5, lights)
        return [len(batches), total >> 16, total & 0xFFFF], [len(lights), light >> 16, light & 0xFFFF]

    late = 0
    for n in range(LAST):
        if going:
            world.stand(component, [p + s * n for p, s in zip(PLACE, STEP)], TURN, SIZE)
            world.tick(component, SECONDS)
            going = world.going(component)
        if n + 1 in DRAWN or n >= DRAWN[-1]:
            things, lights = picture()
            if n < DRAWN[-1]:
                drawn += things
                lit += lights
            elif things[0] or not going:
                late = n + 1 if going else 0
                break
        if n + 1 == DRAWN[-1] and any(drawn[::3]):
            break
    return drawn + ([late, *things] if late else [0] * 4), lit


def share(_):
    """One processor's part of the list."""
    from ark_image import Ark, Unanswered
    import particle_draw
    import particle_objects as P
    names = [m[1] for m in re.finditer(r"^particle system\t(/\S+) \(", LIST.read_text(), re.M)]
    a = Ark()
    P.answer_engine(a)
    templates, world = P.Templates(a), P.World(a)
    drawer = particle_draw.Drawer(a, world)
    reached = [a.watch(DRAWS), a.watch(LIGHTS)]
    out = []
    while True:
        with NEXT.get_lock():
            at, NEXT.value = NEXT.value, NEXT.value + 1
        if at >= len(names):
            break
        file = EFFECTS / (re.sub("^/Engine/", "Engine/Content/", re.sub("^/Game/", "ShooterGame/Content/", names[at])) + ".uasset")
        mark = a.mark()
        try:
            out.append((names[at], play(a, templates, world, drawer, next(iter(P.read_effects([file])))), ""))
        except Unanswered as e:
            out.append((names[at], None, str(e).split(" < ")[0]))
        a.release(mark)
    return out, [r[0] for r in reached]


@family("drawn")
def drawn(a, sheet):
    if not EFFECTS.exists():
        raise SystemExit("bash tools/effect-files.sh fetches the effects first")
    axes = lambda name, by="xyz": " ".join(f"{name}.{x}" for x in by)
    asked = f"seed {axes('place')} {axes('turn', 'xyzw')} {axes('size')} {axes('step')} {axes('eye')} seconds"
    for name in (DRAWS, LIGHTS):
        sheet.function(name, asked, " ".join(f"count.{t} high.{t} low.{t}" for t in DRAWN) + " late count.late high.late low.late" * (name == DRAWS))
    with ProcessPoolExecutor(os.cpu_count(), multiprocessing.get_context("fork")) as pool:
        for answers, reached in pool.map(share, range(os.cpu_count())):
            for name, blocks in zip((DRAWS, LIGHTS), reached):
                sheet.heads[name][2][0].update(blocks)
            for name, numbers, why in answers:
                if why:
                    sheet.missed.append(f"%! {name}\t{why}")
                    continue
                question = (SEED, *PLACE, *TURN, *SIZE, *STEP, *EYE, SECONDS)
                for function, own in zip((DRAWS, LIGHTS), numbers):
                    # Few effects have lights: only theirs are asked about.
                    if function == DRAWS or any(own[::3]):
                        sheet.add(function, name, question, own)
                        sheet.proves(function, name, [name])
    sheet.lines.sort()
    sheet.proofs.sort()
