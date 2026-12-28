"""What every creature is by its class, asked of ARK's own code: its name, the mind it gets, what its death is worth, how heavy
it is to drag, how far it is told of, how big its capsule is, whether it can be tamed, and whether anything can knock it out."""
import re
import struct

from content_questions import listed, name_number
from cooked import apply
from engine_calls import BUILT_PARTS
from questions import family, text_number
from speed_questions import KINDS
from world import DINO, STATUS, TRIBE_TEAM

NAME, WORTH, DRAGS, REACHES, TAMES = (f"{DINO}::GetDescriptiveName", "APrimalCharacter::GetKillXP", f"{DINO}::GetBaseDragWeight", f"{DINO}::GetNetStasisAndRangeMultiplier", f"{DINO}::CanTame")
MIND, SIZE, DROWSY = "APawn::SpawnDefaultController", "UCapsuleComponent::GetCollisionShape", f"{STATUS}::AdjustStatusValueModification"
CAPSULE, STATE, TORPOR = "UCapsuleComponent", "AShooterGameState", 2
DODO = "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP"


@family("creature_is", NAME, WORTH, DRAGS, REACHES, TAMES, MIND, SIZE, DROWSY)
def creature_is(w, rows):
    a = w.ark
    rows.head(NAME, ["level"], ["name"])
    rows.head(MIND, [], ["mind"])
    rows.head(WORTH, ["level", "per_level"], ["worth"])
    rows.head(DRAGS, [], ["weight"])
    rows.head(REACHES, [], ["times"])
    rows.head(SIZE, [], ["radius", "half_height"])
    rows.head(TAMES, ["asleep", "awake_way", "tamed"], ["may"])
    rows.head(DROWSY, ["by"], ["by"])
    told = {}

    def spawned(a):
        named = a.class_names.get(a.arg(1), "")
        # A class of the engine's own goes by its C++ name here, whose first letter only says it is an actor.
        told["mind"] = named if "/" in named else named[1:]
        return 0
    a.answer_all(r"UWorld::SpawnActor(?:<\w+>)?", lambda m: spawned)
    a.answer("AShooterGameState::AllowDinoTame", lambda a: 1)
    # Two switches a server is started with, both off.
    a.set_global("bNoDescriptiveLevel", b"\0")
    a.set_global("GNPCNetworkStasisRangeScalePlayerCountEnd", b"\0\0\0\0")
    a.set(w.world, "UWorld", "GameState", w.state)
    a.set(w.state, STATE, "MaxTamedDinos", 5000.0)
    a.set(w.state, STATE, "NumTamedDinos", 0)

    # Built as ARK builds it, whose constructor says how big it is where no class does.
    a.built_parts = re.compile(BUILT_PARTS.pattern + "|UCapsuleComponent")

    def named(who):
        said = a.alloc(16, note="its name")
        a.call(NAME, who, said)
        return a.wide(a.u64(said)) if a.i32(said + 8) else ""

    # The words around a name are kept from the first time one is asked for, so they have to be older than every question.
    first, *_ = w.standing(DINO, DODO)
    w.give_status(first, DODO)
    named(first)

    def one(thing):
        native, package = thing
        built = a.get(w.thing(native, package), DINO, "CapsuleComponent")
        apply(a, built, CAPSULE, w.cooked.part_defaults(package, "CapsuleComponent")[1])
        who, capsule, _, _ = w.standing(native, package)
        status = w.give_status(who, package)
        a.set(w.blueprint_class(package), "UClass", "ClassDefaultObject", w.copy(DINO, who))
        a.set(who, DINO, "TargetingTeam", 0)
        again = a.between_questions(who, a.keep(capsule), a.keep(built))

        def ask(function, inputs, call, obj=who, kind=DINO, marks=(), unsaid=(), by=None):
            def asked():
                again()
                told.clear()
                if by:
                    by()
                with rows.reading(function, package, obj, kind, marks=marks, unsaid=("TargetingTeam", *unsaid)):
                    out = call()
                rows.add(function, package, inputs, out)
            rows.part(f"{function.split('::')[1]} {' '.join(map(str, inputs))}", asked)

        for level in (1, 37):
            ask(NAME, [level], lambda: [text_number(named(who))], marks=("bIsVehicle", "bUseBP_OverrideDinoName"), by=lambda: a.set(status, STATUS, "BaseCharacterLevel", level))

        def mind():
            a.call(MIND, who)
            return [name_number(told["mind"]) if told.get("mind") else 0.0]
        ask(MIND, [], mind, by=lambda: a.set(who, DINO, "Controller", 0))

        def leveled(level):
            a.set(status, STATUS, "BaseCharacterLevel", level)
            a.set(status, STATUS, "KillXPMultiplierPerCharacterLevel", 0.1)
        for level in (1, 41):
            ask(WORTH, [level, 0.1], lambda: [a.call(WORTH, who, returns="float")], marks=("bNoKillXP",), by=lambda: leveled(level))
        ask(DRAGS, [], lambda: [a.call(DRAGS, who, returns="float")])
        ask(REACHES, [], lambda: [a.call(REACHES, who, returns="float")], unsaid=("OverrideStasisComponentRadius",))

        def size():
            shape = a.alloc(a.layouts.size("FCollisionShape"), "FCollisionShape")
            a.call(SIZE, built, shape, 0.0)
            return list(struct.unpack("<2f", a.read(shape + 4, 8)))
        # Where it stands and how it is stretched, `parts` asks.
        ask(SIZE, [], size, obj=built, kind=CAPSULE, unsaid=("ComponentToWorld",))

        def may():
            return [float(a.call(TAMES, who, 0, told["way"]) & 0xFF)]

        def lies(asleep, way, tamed):
            told["way"] = way
            a.set(who, DINO, "bIsSleeping", asleep)
            a.set(who, DINO, "TamingTeamID", TRIBE_TEAM)
            a.set(who, DINO, "TargetingTeam", TRIBE_TEAM if tamed else 0)
        for asleep, way, tamed in ((1, 0, 0), (0, 0, 0), (0, 1, 0), (1, 0, 1)):
            ask(TAMES, [asleep, way, tamed], may, marks=("bCanBeTamed", "bPreventSleepingTame"), by=lambda: lies(asleep, way, tamed))

        def drowsy(by):
            at = a.alloc(16, note="by how much")
            a.write(at, struct.pack("<f", by))
            a.call(DROWSY, status, TORPOR, at, 0, 0)
            return [a.f32(at)]
        ask(DROWSY, [10.0], lambda: drowsy(10.0), marks=("bCanBeTorpid",))

    creatures = [(native, package) for native in KINDS for package in listed("creature", native, mods=True)]
    w.cooked.read([package for _, package in creatures[::rows.some]])
    rows.each(creatures, one)
