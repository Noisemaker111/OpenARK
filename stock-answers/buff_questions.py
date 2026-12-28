"""Questions about buffs, for every one of `ark-server-list/content.tsv`."""
import struct

from content_questions import LIST, default_object, name_number
from cooked import class_package
from engine_calls import construct
from item_use_questions import BODY, STATUS, SURVIVOR
from questions import family

CREATURE, DODO = "APrimalDinoCharacter", "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP"
CHANGE = "FPrimalCharacterStatusValueModifier"


def kept_kind(name):
    """The class of what a lasting buff keeps, a Blueprint's or a C++ one without the letter in front."""
    return name_number(name if "/" in name else name[1:])


def buffs_listed():
    rows = (line.rstrip("\n").split("\t") for line in LIST.open() if not line.startswith("#"))
    return [(r[1], r[2]) for r in rows if r[0] == "buff" and r[3] == "ARK" and not r[4]]


@family("buffs", "APrimalBuff::GetBuffType_Implementation")
def buff_types(w, rows):
    """Good, bad or neither, for every buff there is. One whose script says so is asked through its script."""
    a, function = w.ark, "APrimalBuff::GetBuffType_Implementation"
    rows.head(function, ["asked"], ["type"])
    natives = dict(buffs_listed())

    def ask(package):
        w.blueprint_class(package)
        kind = natives[package]
        scripted = w.cooked.defaults(package).get(("bOverrideBuffType", 0), {"value": False})["value"]
        obj = w.thing(kind, package) if scripted else default_object(w, kind, package)
        with rows.reading(function, package, obj, kind, marks=("bOverrideBuffType",)):
            got = a.call(function, obj)
        rows.add(function, package, ["now"], [float(struct.unpack("<i", struct.pack("<I", got & 0xFFFFFFFF))[0])])
    rows.each(list(natives), ask)


BEGINS = "APrimalBuff::BeginPlay"
STARTS = ["lasts", "clock", "their_clock", "ticks", "keeps", "shmup", "changes", "stat", "amount", "speed", "goes_on", "sets", "sets_extra", "label", "air", "water", "food", "cold", "heat", "harm", "held", "prone", "weighs", "no_jump", "ends", "told", "wades", "dismounts", "drops"]
# What a buff multiplies of its wearer's, told as how many times what it was.
SHARED = ("SubmergedOxygenDecreaseSpeed", "ExtraWaterConsumptionMultiplier", "ExtraFoodConsumptionMultiplier")
# The yes-or-no values a buff tests as it goes on and whose outcome is compared.
STARTS_BY = {"bUsesInstigator", "bUseBPSetupForInstigator", "bIsBuffPersistent", "bUseBuffTickServer", "bUseBuffTickClient", "bUseRemoteClientTick", "bBuffForceNoTick", "bBuffForceNoTickDedicated", "bDestroyOnTargetStasis", "bAllowBuffStasis",
             "bRequireController", "bForceInstigatorTick", "bForceSelfTick", "bOnlyTickIfPlayerCharacter", "bImmobilizeTarget", "bForcePlayerProne", "bOverrideInventoryWeightMultipliers",
             "bUseInventoryWeightMultipliers", "bPreventJump", "bEnableUnderwaterWalking", "bDoCharacterDetachment", "bDoCharacterDetachmentIncludeRiding", "bDoCharacterDetachmentIncludeCarrying"}
# Looked at on the way, and told by other questions or not at all.
NOT_TOLD = ("ExtraActivationSoundToPlay", "ForceNetworkSpatializationMaxLimitBuffType", "ForceNetworkSpatializationBuffMaxLimitRange", "ForceNetworkSpatializationBuffMaxLimitNum", "Children", "OwnedComponents")


def wearers(w):
    """A survivor on foot and a wild creature that buffs are put on, each with values, and what moves the survivor."""
    a = w.ark
    body, _, moves, moves_kind = w.standing(BODY, SURVIVOR)
    beast, _, _, _ = w.standing(CREATURE, DODO)
    a.set(moves, moves_kind, "PawnOwner", body)
    a.set(w.blueprint_class(SURVIVOR), "UClass", "ClassDefaultObject", w.thing(BODY, SURVIVOR))
    parts = {}
    for who, kind in ((body, BODY), (beast, CREATURE)):
        status = parts[who] = construct(a, STATUS)
        a.set(who, kind, "MyCharacterStatusComponent", status)
        for field, value in (("Outer", who), ("bHasCachedOwner", 1), ("CachedOwner", who)):
            a.set(status, STATUS, field, value)
        for i in range(12):
            a.set(status, STATUS, "MaxStatusValues", 100.0 + 10 * i, i)
            a.set(status, STATUS, "CurrentStatusValues", 50.0 + i, i)
        stands(a, who)
    a.set(beast, CREATURE, "TargetingTeam", 0)
    return body, beast, parts, moves, moves_kind


def stands(a, actor):
    """Puts an actor's root in the middle of the world, upright."""
    root = a.get(actor, "AActor", "RootComponent")
    a.set(root, "USceneComponent", "bIgnoreParentTransformUpdate", 0)
    a.set(root, "USceneComponent", "ComponentToWorld", struct.pack("<12f", 0, 0, 0, 1, 0, 0, 0, 0, 1, 1, 1, 0))


def scripts_told(w, now):
    """`told(event)` answers calls of a script event: it notes in `now` whether the one it is raised on has a body for it."""
    a = w.ark

    def told(name):
        def heard(a):
            # An event no Blueprint of it has a body for is told to nobody.
            now[name] = int(w.blueprints.find(a.u64(a.arg(0) + 0x10), name) not in (0, *a.no_code))
            return 0
        return heard
    return told


@family("buff_starts", BEGINS)
def buff_starts(w, rows):
    """What a buff does as it goes on somebody: how long it lasts, when it next has something to do and who moves it on, and all it
    changes on a survivor and on a creature. What its own scripts then do is compared with the scripts."""
    a = w.ark
    rows.head(BEGINS, ["who", "roll", "change", "wears"], STARTS)
    a.set_global("GWorldIsSaveGame", b"\0")
    a.set_global("GIsOfficialServer", b"\0")
    body, beast, parts, moves, moves_kind = wearers(w)
    now, ended = {}, set()
    told = scripts_told(w, now)

    def timer(a):
        now["lasts"] = a.farg(2)

    def immobilize(a):
        now["held"] = a.arg(1) & 0xFF

    def ticks(a):
        now["ticks"] = int(a.arg(1) & 0xFF)

    a.answer("AActor::BeginPlay", lambda a: None)
    a.answer("AActor::SetTickFunctionEnabled", ticks)
    a.answer("NewObject<UPrimalBuffPersistentData>", lambda a: w.new(a.arg(1)))
    # Where it stands is told elsewhere.
    a.answer("?SetActorRotation@AActor@@QEAA_NVFRotator@@@Z", lambda a: 1)
    a.answer("USceneComponent::AttachTo", lambda a: None)
    a.answer("UGameplayStatics::PlaySoundAtLocation", lambda a: None)
    a.answer("?InternalSetTimer@FTimerManager@@AEAAXAEBVFTimerUnifiedDelegate@@M_NM1@Z", timer)
    a.answer("APrimalCharacter::Immobilize", immobilize)
    a.answer("APrimalCharacter::SetUnderwaterWalkingEnabled", lambda a: now.__setitem__("wades", a.arg(1) & 0xFF))
    a.answer("UCharacterMovementComponent::Prone", lambda a: None)
    a.answer("ACharacter::Prone", lambda a: now.__setitem__("prone", 1))
    a.answer_all(r"A(?:Primal|Shooter|PrimalDino)Character::DoCharacterDetachment", lambda m: lambda a: now.update(dismounts=a.arg(1) & 0xFF, drops=a.arg(2) & 0xFF))
    a.answer("APrimalBuff::Deactivate", lambda a: ended.add(a.arg(0)))
    a.answer("UWorld::OverlapMultiInternalOctree", lambda a: 0)
    for name in ("BPSetupForInstigator", "BPPreSetupForInstigator", "BPPreventCharacterStatusValueModifiers", "BPNotifyOtherBuffActivated"):
        a.answer(f"APrimalBuff::{name}", told(name))
    shared = a.keep(body)

    natives = dict(buffs_listed())
    w.cooked.read(list(natives))

    def one(package):
        values = w.cooked.defaults(package)
        cancels = [class_package(c) for c in values.get(("BuffClassesToCancelOnActivation", 0), {"value": []})["value"]]
        cancels = [c for c in cancels if c][:4]
        w.cooked.read(cancels)
        kind = natives[package]
        buff = w.thing(kind, package)
        stands(a, buff)
        others = [w.thing("A" + w.cooked.native(c), c) for c in cancels]
        again = a.between_questions(buff, shared)

        def ask(who, roll):
            again()
            now.clear()
            ended.clear()
            now.update(lasts=0.0, ticks=1, held=0, wades=0, prone=0, dismounts=0, drops=0, BPSetupForInstigator=0)
            to, of = (beast, CREATURE) if who == "creature" else (body, BODY)
            a.set(moves, moves_kind, "MovementMode", 2 if who == "falling" else 1)
            status = parts[to]
            for field in ("Owner", "Instigator"):
                a.set(buff, "AActor", field, to)
            if others:
                worn = a.alloc(8 * len(others) + 8, note="what is worn")
                a.write(worn, struct.pack(f"<{len(others)}Q", *others) + bytes(8))
                a.set(to, "APrimalCharacter", "Buffs", struct.pack("<Qii", worn, len(others), len(others) + 1))
            before = {name: a.get(status, STATUS, name) for name in SHARED}
            a.rolls[:] = [roll, roll]
            with rows.reading(BEGINS, package, buff, kind, marks=STARTS_BY, unsaid=NOT_TOLD):
                a.call(BEGINS, buff)
            a.rolls[:] = []
            get = lambda name: a.get(status, STATUS, name)
            share = lambda name: get(name) / before[name]
            clock, theirs = (a.get(buff, kind, f"NextBuffTickTime{of}") - a.get(buff, kind, f"LastBuffTickTime{of}") for of in ("Server", "Client"))
            kept = a.get(buff, kind, "MyBuffPersistentData")
            ticks = 2 if a.get(buff, kind, "bBuffTickByInstigator") else now["ticks"]
            start = [now["lasts"], clock, theirs, float(ticks), kept_kind(a.class_names[a.u64(kept + 0x10)]) if kept else 0.0, float(a.get(buff, kind, "bIsHighRiskMissionBuff"))]
            multipliers = [*(share(name) for name in SHARED), get("DefaultHypothermicInsulation"), get("DefaultHyperthermicInsulation"),
                           a.get(to, BODY, "BuffExtraDamageMultiplier") if to == body else 1.0]
            rest = multipliers + [float(v) for v in (now["held"], now["prone"], get("bForceRefreshWeight"), get("bPreventJump"), len(ended), now["BPSetupForInstigator"], now["wades"], now["dismounts"], now["drops"])]
            at, count, _ = struct.unpack("<Qii", a.read(status + a.layouts.field(STATUS, "StatusValueModifiers")[0], 16))
            size = a.layouts.size(CHANGE)
            number = a.get(buff, kind, "FNameInt")
            for k in range(max(count, 1)):
                change = [0.0] * 7
                if count:
                    of = at + size * k
                    label = a.get(of, CHANGE, "StatusValueModifierDescriptionIndex")
                    change = [float(a.get(of, CHANGE, "ValueType")), a.get(of, CHANGE, "AmountToAdd"), a.get(of, CHANGE, "SpeedToAdd"), *(float(a.get(of, CHANGE, f)) for f in ("bContinueOnUnchangedValue", "bSetValue", "bSetAdditionalValue")),
                              float(label - number if number <= label < number + 64 else 100000 + label)]
                rows.add(BEGINS, package, [who, roll, k, ",".join(cancels) or "-"], [*start, float(count), *change, *rest])

        # The clock's shortest and longest wait: any other roll lies between.
        falls = values.get(("bForcePlayerProne", 0), {"value": False})["value"]
        for who, roll in (("survivor", 0), ("creature", 32767), *([("falling", 0)] if falls else ())):
            rows.part(who, lambda: ask(who, roll))
    rows.each(list(natives), one)
