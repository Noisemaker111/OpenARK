"""The body of every status class of the list: what a second of living does to all its values, and what it leaves of the speed
of the one who has it. Our side reads the class from its cooked file and lives the same second."""
import struct

from content_questions import listed
from questions import family
from world import DINO, STATUS, TRIBE_TEAM

COMPONENT = "UPrimalCharacterStatusComponent"
TICK, PACE, CHANGE = f"{COMPONENT}::TickStatus", f"{COMPONENT}::GetMovementSpeedModifier", f"{COMPONENT}::ModifyCurrentStatusValue"
SURVIVOR = "AShooterCharacter"
VALUES = ["Health", "Stamina", "Torpidity", "Oxygen", "Food", "Water", "Temperature", "Weight", "Melee", "Speed", "Fortitude", "Crafting"]
HEALTH, STAMINA, TORPOR, OXYGEN, FOOD, WATER, TEMPERATURE, WEIGHT, _, SPEED, FORTITUDE, _ = range(12)
MODES = {"walks": 1, "falls": 2, "swims": 3, "flies": 4}
# How it lives this second. `long`: seconds since anything of its body went up or down.
SCENE = ["mode", "tamed", "ridden", "runs", "moves", "under", "awake", "stance", "age", "waking", "carrying", "swimmer", "robot", "food_in_bag", "long"]
PLAIN = dict(mode="walks", tamed=0, ridden=0, runs=0, moves=0, under=0, awake=1, stance="stands", age=1.0, waking=0, carrying=0, swimmer=0, robot=0, food_in_bag=0, long=1000.0)
# What there is of each value, as a part of the most there can be; the rest is at half.
START = ["Health", "Stamina", "Torpidity", "Oxygen", "Food", "Water", "Weight"]
HALF = dict.fromkeys(START, 0.5)
# Stats of its own, over the class's: a body with none of these skips what they do.
SPEED_STAT, FORTITUDE_STAT, AIR = 0.5, 20.0, 1.5
# By ARK's `StatusStateDefinitions`: outside a survivor's body the air is only as warm as the scene says.
AIRS = {"mild": 25.0, "cold": -20.0, "hot": 60.0}


def living():
    """Each thing a second of living asks about, by itself, on an owned one and on a wild one."""
    for tamed in (0, 1):
        own = {**PLAIN, "tamed": tamed}
        yield own, {}, "mild"
        yield {**own, "awake": 0}, {}, "mild"
        yield own, {"Food": 0.0}, "mild"
        yield {**own, "awake": 0}, {"Food": 0.0}, "mild"
        yield {**own, "age": 0.25}, {}, "mild"
        yield {**own, "under": 1, "mode": "swims", "moves": 1}, {}, "mild"
        yield {**own, "under": 1, "mode": "swims", "long": 7.0}, {"Oxygen": 0.0}, "mild"
        yield {**own, "long": 0.5}, {}, "mild"
    own = {**PLAIN, "tamed": 1}
    yield {**own, "waking": 1, "tamed": 0}, {}, "mild"
    yield {**own, "waking": 1, "tamed": 0, "awake": 0}, {}, "mild"
    yield {**own, "carrying": 1}, {}, "mild"
    yield {**own, "robot": 1}, {}, "mild"
    yield {**own, "age": 0.25}, {"Food": 0.0}, "mild"
    yield {**own, "food_in_bag": 1}, {"Food": 0.0}, "mild"
    yield {**own, "moves": 1}, {}, "mild"
    yield {**own, "ridden": 1, "runs": 1, "moves": 1}, {}, "mild"
    yield {**own, "runs": 1, "moves": 1}, {}, "mild"
    yield {**own, "ridden": 1, "mode": "flies", "moves": 1}, {}, "mild"
    yield {**own, "ridden": 1, "mode": "flies"}, {}, "mild"
    yield {**own, "ridden": 1, "mode": "swims", "moves": 1}, {}, "mild"
    yield {**own, "ridden": 1, "mode": "swims", "moves": 1, "swimmer": 1}, {}, "mild"
    yield {**own, "stance": "crouches", "runs": 1, "ridden": 1, "moves": 1}, {}, "mild"
    yield {**own, "stance": "lies", "runs": 1, "ridden": 1, "moves": 1}, {}, "mild"
    yield {**own, "mode": "falls"}, {}, "mild"
    for long in (2.0, 4.0, 7.0, 12.0):
        yield {**own, "long": long}, {}, "mild"
        yield {**own, "long": long}, {"Stamina": 0.0}, "mild"
    yield own, {"Health": 0.05}, "mild"
    yield own, {"Health": 1.0, "Stamina": 1.0, "Torpidity": 0.0, "Oxygen": 1.0, "Food": 1.0, "Water": 1.0}, "mild"
    yield own, {"Water": 0.0}, "mild"
    yield {**own, "awake": 0}, {"Water": 0.0}, "mild"
    for air in ("cold", "hot"):
        yield own, {}, air
        yield {**own, "stance": "crouches"}, {}, air


def going():
    """What its body leaves of its pace: light and loaded, spent, hurt, in the water and out of its depth."""
    for tamed in (0, 1):
        own = {**PLAIN, "tamed": tamed}
        for mode in ("walks", "swims", "flies"):
            yield {**own, "mode": mode}, {}, "mild"
            yield {**own, "mode": mode}, {"Stamina": 0.0}, "mild"
            yield {**own, "mode": mode}, {"Weight": 1.0}, "mild"
        yield {**own, "mode": "swims", "swimmer": 1}, {}, "mild"
        yield own, {"Health": 0.02}, "mild"
        yield own, {"Weight": 0.0}, "mild"
        yield own, {"Weight": 0.85}, "mild"
        yield {**own, "runs": 1}, {}, "mild"


def changing():
    """One change of one value, and what it costs the others: what a body never comes to by itself is asked here."""
    own = {**PLAIN, "tamed": 1}
    asleep, crouches, lies = {**own, "awake": 0}, {**own, "stance": "crouches"}, {**own, "stance": "lies"}
    for has in ({}, {"Food": 0.0}, {"Water": 0.0}, {"Health": 0.02}):
        for by in (5.0, -5.0):
            yield own, has, "mild", "Torpidity", by
    for scene in (own, crouches, lies):
        for by in (5.0, -1.0, -5.0):
            yield scene, {}, "mild", "Stamina", by
    for scene in (own, crouches, lies, asleep, {**own, "age": 0.25}, {**own, "tamed": 0, "waking": 1}, {**own, "carrying": 1}):
        yield scene, {}, "mild", "Food", -5.0
    yield own, {}, "cold", "Food", -5.0
    for scene in (own, crouches, lies, asleep):
        yield scene, {}, "mild", "Water", -5.0
    yield own, {}, "hot", "Water", -5.0
    for by in (5.0, -5.0):
        yield own, {}, "mild", "Health", by


def wearer_of(w, native):
    """Who has the body: a survivor for theirs, for any other a creature with nothing of its own to say."""
    a = w.ark
    kind = SURVIVOR if native == "UPrimalPlayerStatusComponent" else DINO
    who = w.made(kind, {})
    moves = a.get(who, kind, "CharacterMovement")
    a.set(who, kind, "Role", 3)
    return who, kind, moves


def with_body(w, native, package):
    """The same with a body of status class `package`, at level 1."""
    a = w.ark
    who, kind, moves = wearer_of(w, native)
    first = w.made(native, w.cooked.defaults(package))
    cls = w.blueprint_class(package)
    a.set(cls, "UClass", "ClassDefaultObject", first)
    status = w.copy(STATUS, first)
    for obj, k, field, value in ((status, STATUS, "Class", cls), (who, kind, "MyCharacterStatusComponent", status), (status, STATUS, "CachedOwner", who), (status, STATUS, "bHasCachedOwner", 1), (status, STATUS, "World", w.world), (status, STATUS, "bRegistered", 1), (status, STATUS, "BaseCharacterLevel", 1)):
        a.set(obj, k, field, value)
    return who, kind, moves, status


def bodies():
    """Every status class of the list with its C++ class."""
    return [(native, package) for native in ("UPrimalDinoStatusComponent", "UPrimalPlayerStatusComponent") for package in listed("creature stats", native)]


@family("body", TICK, PACE, CHANGE)
def body(w, rows):
    a = w.ark
    columns = [*SCENE, *(f"has.{n}" for n in START), "air"]
    rows.head(TICK, columns, [*(f"change.{n}" for n in VALUES[:6]), "learned", "relieved", "until_relief", "dies"])
    rows.head(PACE, columns, ["part"])
    rows.head(CHANGE, [*columns, "value", "by"], [*(f"change.{n}" for n in VALUES[:6]), "relieved"])
    now, news = dict(PLAIN), {}
    a.answer("APrimalCharacter::IsConscious", lambda a: now["awake"])
    a.answer("APrimalCharacter::IsSubmerged", lambda a: now["under"])
    a.answer("APrimalCharacter::IsWatered", lambda a: now["under"])
    a.answer("APrimalCharacter::IsMoving", lambda a: now["moves"])
    a.answer("APrimalCharacter::IsRunning", lambda a: now["runs"])
    a.answer("AShooterCharacter::IsRunning", lambda a: now["runs"])
    a.answer("APrimalCharacter::IsUnderwaterWalking", lambda a: 0)
    a.answer("APrimalCharacter::IsProneOrSitting", lambda a: int(now["stance"] == "lies"))
    a.answer("AShooterCharacter::IsProneOrSitting", lambda a: int(now["stance"] == "lies"))
    a.answer("APrimalCharacter::IsSitting", lambda a: 0)
    a.answer("APrimalDinoCharacter::GetBestInventoryFoodItem", lambda a: w.world if now["food_in_bag"] else 0)
    # Told, not done: what comes of these is asked elsewhere.
    a.answer(f"{COMPONENT}::AddExperience", lambda a: news.__setitem__("learned", news["learned"] + a.farg(1)))
    for poop in ("APrimalDinoCharacter::Poop", "APrimalCharacter::Poop"):
        a.answer(poop, lambda a: news.__setitem__("relieved", news["relieved"] + 1.0) or 0)
    for die in ("APrimalDinoCharacter::Die", "AShooterCharacter::Die", "APrimalCharacter::Die"):
        a.answer(die, lambda a: news.__setitem__("dies", 1.0) or 1)
    # The script 21 of them have for each change is proven with the other scripts; here it leaves the change as it is.
    a.answer(f"{COMPONENT}::BPAdjustStatusValueModification", lambda a: a.farg(2))
    for later in (f"{COMPONENT}::ChangedStatusState", f"{COMPONENT}::ServerSyncReplicatedValues", f"{COMPONENT}::RefreshTemperature", f"{COMPONENT}::NetSyncMaxStatusValues", f"{COMPONENT}::UpdateWeightStat", f"{COMPONENT}::UpdateInventoryWeight", "AShooterGameMode::AddToTribeLog", "FTimerManager::InternalSetTimerForNextTick"):
        a.answer(later, lambda a: 0)

    def one(thing):
        native, package = thing
        who, kind, moves, status = with_body(w, native, package)
        most = [a.get(status, STATUS, "MaxStatusValues", i) for i in range(12)]
        # What `InitializeComponent` notes of the class, before a level or a mod changes it.
        a.set(status, STATUS, "OriginalMaxTorpor", most[TORPOR])
        a.set(status, STATUS, "DefaultMaxOxygen", most[OXYGEN])
        # Grown a little: more torpor to have, and more breath.
        for i, more in ((TORPOR, 1.5), (OXYGEN, AIR)):
            a.set(status, STATUS, "MaxStatusValues", most[i] * more, i)
            most[i] = a.get(status, STATUS, "MaxStatusValues", i)
        again = a.between_questions(who)
        time = a.get(w.world, "UWorld", "TimeSeconds")

        def lives(scene, has, air):
            again()
            now.update(scene)
            news.update(learned=0.0, relieved=0.0, dies=0.0)
            a.set(moves, "UShooterCharacterMovement", "MovementMode", MODES[scene["mode"]])
            a.set(who, kind, "TargetingTeam", TRIBE_TEAM if scene["tamed"] or kind == SURVIVOR else 0)
            a.set(who, kind, "bIsCrouched", int(scene["stance"] == "crouches"))
            a.set(who, kind, "bIsWaterDino", scene["swimmer"])
            if kind == DINO:
                for field, value in (("bHasRider", scene["ridden"]), ("bIsBaby", int(scene["age"] < 1)), ("BabyAge", scene["age"]), ("bIsWakingTame", scene["waking"]), ("BabyGestationProgress", 0.5 if scene["carrying"] else 0.0), ("bIsRobot", scene["robot"])):
                    a.set(who, kind, field, value)
                if scene["tamed"] or scene["waking"]:
                    a.call(f"{COMPONENT}::SetTameable", status, 1)
            for field in ("LastDecreasedStatusValuesTimes", "LastIncreasedStatusValuesTimes", "LastDepletedStatusValuesTimes"):
                for i in range(12):
                    a.set(status, STATUS, field, time - scene["long"], i)
            a.set(who, kind, "LastTimeInSwimming", time - (0.0 if scene["mode"] == "swims" else 100.0))
            a.set(status, STATUS, "LastReplicatedCurrentStatusValuesTime", time)
            # The first food it burns makes it relieve itself; ARK then rolls how much more it takes to the next time.
            a.set(status, STATUS, "PoopItemFoodConsumptionCache", 0.0)
            parts = {**HALF, **has}
            values = [most[i] * parts.get(n, 0.0) for i, n in enumerate(VALUES)]
            values[TEMPERATURE] = AIRS[air]
            values[SPEED], values[FORTITUDE] = SPEED_STAT, FORTITUDE_STAT
            for i, v in enumerate(values):
                a.set(status, STATUS, "CurrentStatusValues", v, i)
            for i in range(8):
                a.call(f"{COMPONENT}::UpdatedCurrentStatusValue", status, i, 0.0, 0, 0, 1, 1)
            # One that is knocked out is so however little torpor is left; one that is awake has not enough of it.
            a.set(status, STATUS, "CurrentStatusStates", 0 if scene["awake"] else 1, TORPOR)
            news.update(learned=0.0, relieved=0.0, dies=0.0)
            return [scene[k] for k in SCENE] + [parts[n] for n in START] + [air]

        def held():
            return [a.get(status, STATUS, "CurrentStatusValues", i) for i in range(12)]

        with rows.reading(TICK, package, status, STATUS, marks=TICK_MARKS, unsaid=UNSAID):
            for scene, has, air in living():
                given = lives(scene, has, air)
                before = held()
                a.rolls[:] = [16384] * 8
                a.call(TICK, status, 1.0, 1)
                after = held()
                rows.add(TICK, package, given, [*(after[i] - before[i] for i in range(6)), news["learned"], news["relieved"], a.get(status, STATUS, "PoopItemFoodConsumptionCache"), news["dies"]])
        with rows.reading(CHANGE, package, status, STATUS, marks=CHANGE_MARKS, unsaid=UNSAID):
            for scene, has, air, value, by in changing():
                given = lives(scene, has, air)
                before = held()
                a.rolls[:] = [16384] * 8
                a.call(CHANGE, status, VALUES.index(value), by, 0, 0, 0, 0, 0, 0, 0)
                after = held()
                rows.add(CHANGE, package, [*given, value, by], [*(after[i] - before[i] for i in range(6)), news["relieved"]])
        with rows.reading(PACE, package, status, STATUS, marks=PACE_MARKS, unsaid=UNSAID):
            for scene, has, air in going():
                given = lives(scene, has, air)
                rows.add(PACE, package, given, [a.call(PACE, status, returns="float")])

    rows.each(bodies(), one)


TICK_MARKS = ("bInfiniteStats", "bInfiniteFood", "bCanSuffocate", "bForceGainOxygen", "bCanSuffocateIfTamed", "bConsumeWaterAutomatically", "bConsumeFoodAutomatically", "bAutomaticallyUpdateTemperature", "bAddExperienceAutomatically", "bRunningConsumesStamina", "bWalkingConsumesStamina", "bNoStaminaRecoveryWhenStarving", "bFreezeStatusValues", "bReplicateGlobalStatusValues")
CHANGE_MARKS = ("bInfiniteFood", "bFreezeStatusValues", "bReplicateGlobalStatusValues")
PACE_MARKS = ("bForceDefaultSpeed", "bDontUseSpeedMultipleAsSpeed", "bUseStatusSpeedModifiers", "bFreezeStatusValues", "bCanSuffocate", "bStatusSpeedModifierOnlyFullOrNone", "bIgnoreStatusSpeedModifierIfSwimming", "bRunningUseDefaultSpeed", "bReplicateGlobalStatusValues")
UNSAID = ("bUseBPAdjustStatusValueModification", "BaseCharacterLevel")
