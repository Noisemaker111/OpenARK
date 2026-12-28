"""How fast a creature goes and how fast it turns: what its class makes of walking, running, swimming, flying, a rider, a
charge, its sex, its age and whose it is. Asked of every creature of the list; our side answers from its cooked class."""
import math
import struct

from content_questions import listed
from engine_calls import weak
from questions import family
from world import DINO, TRIBE_TEAM

SURVIVOR = "AShooterCharacter"

MOVES = "UShooterCharacterMovement"
# The classes made of a creature's; none has speed code of its own.
KINDS = (DINO, "APrimalBotCharacter", "APrimalRaft", "APrimalShip", "APrimalStingerShip", "AVRMainBoss_Character")
FASTEST, RUNNING, TURNING, RUNS = (f"{DINO}::GetMaxSpeedModifier", f"{DINO}::GetRunningSpeedModifier", f"{DINO}::GetRotationRateModifier", "APrimalCharacter::IsRunning")
OWN = f"{MOVES}::GetMaxSpeed"
MODES = {"walks": 1, "falls": 2, "swims": 3, "flies": 4, "custom": 5}
# What a class's script makes of it (nothing: scripts are asked by themselves), what a tired or loaded body leaves of it, and
# the pace a runner has gathered.
SCRIPT, BODY, GATHERED = 1.0, 0.9, 1.3
SCENE = ["mode", "tamed", "ridden", "wants", "female", "charges", "bombed", "age", "fights", "held"]
PLAIN = dict(mode="walks", tamed=0, ridden=0, wants=0, female=0, charges=0, bombed=0, age=1.0, fights=0, held=0)
RUN = ["mode", "wants", "held", "still", "goes", "looks"]
# Set here, not by its class, or answered for a script that is not run here.
UNSAID = ("BabyAge", "ExtraRunningSpeedModifier", "TargetingTeam", "bUseBP_CustomModifier_MaxSpeed", "bUseBP_CustomModifier_RotationRate")
MARKS = {
    FASTEST: ("bFlyerAllowFlyingWithExplosive", "bIsBossDino", "bIsFlyerDino", "bPreventImmobilization", "bScaleExtraRunningSpeedModifier", "bUseBP_CustomModifier_MaxSpeed"),
    TURNING: ("bPreventRotationRateModifier", "bUseBP_CustomModifier_RotationRate"),
    RUNNING: (),
    RUNS: ("bCanRun", "bOnlyAllowRunningWhileFlying", "bPreventRunningWhileWalking", "bAllowRunningWhileSwimming", "bIsRunningCheckIgnoreVelocity", "bFlyingOrWaterDinoPreventBackwardsRun", "bIsWaterDino"),
}


def scenes():
    """Every way of moving, wild and tamed, walking and running, with and without a rider; then each other thing by itself."""
    for mode in MODES:
        for tamed, ridden in ((0, 0), (1, 0), (1, 1)) if mode in ("walks", "swims", "flies") else ((0, 0),):
            for wants in (0, 1):
                yield {**PLAIN, "mode": mode, "tamed": tamed, "ridden": ridden, "wants": wants}
    for wants in (0, 1):
        yield {**PLAIN, "female": 1, "wants": wants}
        yield {**PLAIN, "tamed": 1, "ridden": 1, "charges": 1, "wants": wants}
    yield {**PLAIN, "tamed": 1, "age": 0.25}
    yield {**PLAIN, "mode": "flies", "tamed": 1, "bombed": 1, "wants": 1}
    yield {**PLAIN, "mode": "flies", "fights": 1}
    yield {**PLAIN, "fights": 1}
    yield {**PLAIN, "held": 1, "wants": 1}


def asked_of(function):
    """The scenes that matter to a function: what it does not look at is left as it is."""
    if function == RUNNING:
        return [s for s in scenes() if s == {**PLAIN, "mode": s["mode"], "tamed": s["tamed"], "ridden": s["ridden"], "wants": 1}]
    if function == OWN:
        return [s for s in scenes() if s == {**PLAIN, "mode": s["mode"], "wants": s["wants"]}]
    return list(scenes())


def runs():
    """In each way of moving; not wanting to, kept from it, standing; going and looking further and further off its nose."""
    for mode in MODES:
        yield mode, 1, 0, 0, 0, 0
        yield mode, 1, 0, 1, 0, 0
        for goes in (50, 100, 180) if mode in ("walks", "swims", "flies") else ():
            yield mode, 1, 0, 0, goes, 0
    for looks in (10, 45, 90, 170):
        yield "walks", 1, 0, 0, 0, looks
    yield "walks", 0, 0, 0, 0, 0
    yield "walks", 1, 1, 0, 0, 0


@family("speed", FASTEST, RUNNING, TURNING, RUNS, OWN)
def speed(w, rows):
    a = w.ark
    for function, out in ((FASTEST, "part"), (RUNNING, "part"), (TURNING, "part"), (OWN, "speed")):
        rows.head(function, SCENE, [out])
    rows.head(RUNS, RUN, ["runs"])
    now = {"bomb": 0, "looks": 0.0}
    a.answer("UPrimalCharacterStatusComponent::GetMovementSpeedModifier", lambda a: BODY)
    a.answer(f"{DINO}::BP_GetCustomModifier_MaxSpeed", lambda a: SCRIPT)
    a.answer(f"{DINO}::BP_GetCustomModifier_RotationRate", lambda a: SCRIPT)
    a.answer(f"{DINO}::GetAttachedExplosive", lambda a: now["bomb"])

    def desired(a):
        a.write(a.arg(1), struct.pack("<3f", 0.0, now["looks"], 0.0))
        return a.arg(1)
    a.answer("AController::GetDesiredRotation", desired)
    rider, enemy, mind = w.made(SURVIVOR, {}), w.made(SURVIVOR, {}), w.made("APrimalDinoAIController", {})
    a.set(enemy, SURVIVOR, "TargetingTeam", TRIBE_TEAM + 1)

    def one(thing):
        native, package = thing
        who, _, moves, kind = w.standing(native, package)
        w.give_status(who, package)
        a.set(who, DINO, "Controller", mind)
        a.set(moves, kind, "PawnOwner", who)
        again = a.between_questions(who, a.keep(mind))

        def moving(mode, wants, held, still=0, goes=0):
            again()
            a.set(moves, kind, "MovementMode", MODES[mode])
            angle = math.radians(goes)
            a.set(moves, kind, "Velocity", struct.pack("<3f", *((0, 0, 0) if still else (300 * math.cos(angle), 300 * math.sin(angle), 0))))
            for name, on in (("bWantsToRun", wants), ("bAllowRun", not held), ("bIsFlying", mode == "flies")):
                a.set(who, DINO, name, int(on))

        def ask(function, scene):
            moving(scene["mode"], scene["wants"], scene["held"])
            now.update(bomb=enemy if scene["bombed"] else 0, looks=0.0)
            a.set(who, DINO, "TargetingTeam", TRIBE_TEAM if scene["tamed"] else 0)
            for name, on in (("bHasRider", scene["ridden"]), ("bIsFemale", scene["female"]), ("bIsCharging", scene["charges"]), ("bIsBaby", scene["age"] < 1)):
                a.set(who, DINO, name, int(on))
            a.set(who, DINO, "BabyAge", scene["age"])
            a.set(who, DINO, "ExtraRunningSpeedModifier", GATHERED)
            if scene["ridden"]:
                a.set(who, DINO, "Rider", weak(a, rider))
            a.set(mind, "APrimalDinoAIController", "Target", enemy if scene["fights"] else 0)
            args = (0,) if function == RUNNING else ()
            said = a.call(function, moves if function == OWN else who, *args, returns="float")
            # One whose own speed is 0 has a pace of 0/0, written -1: no number would read as no answer.
            rows.add(function, package, [scene[k] for k in SCENE], [-1.0 if math.isnan(said) else said])

        for function in (FASTEST, RUNNING, TURNING):
            with rows.reading(function, package, who, DINO, marks=MARKS[function], unsaid=UNSAID):
                for scene in asked_of(function):
                    ask(function, scene)
        with rows.reading(OWN, package, moves, kind):
            for scene in asked_of(OWN):
                ask(OWN, scene)
        with rows.reading(RUNS, package, who, DINO, marks=MARKS[RUNS]):
            for mode, wants, held, still, goes, looks in runs():
                moving(mode, wants, held, still, goes)
                now["looks"] = float(looks)
                rows.add(RUNS, package, [mode, wants, held, still, goes, looks], [float(a.call(RUNS, who, returns="bool"))])
    rows.each([(native, package) for native in KINDS for package in listed("creature", native)], one)
