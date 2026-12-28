"""ARK's small rules: functions of a few lines that turn one or two settings of a class into what happens. One table asks them
all of every thing of the list that has such settings; a new one is an entry here and a line in `stock_rule_answers.blood`."""
import re
import struct
from collections import namedtuple

from content_questions import LIST, name_number
from cooked import apply, class_package
from engine_calls import BUILT_PARTS, construct, name_bytes, weak
from questions import family
from speed_questions import MODES
from world import DINO, STATUS

BODY, MIND, MOVES, SHOT = "APrimalCharacter", "APrimalDinoAIController", "UCharacterMovementComponent", "UProjectileMovementComponent"
ITEM, CRATE, DATA, BAG = "UPrimalItem", "APrimalStructureItemContainer_SupplyCrate", "UPrimalGameData", "UPrimalInventoryComponent"
TRAPS = [f"/Game/PrimalEarth/Structures/{name}" for name in ("BaseBearTrap", "BearTrap", "BearTrapLarge")]
# The game data in use is one object: these two of its parents say what is asked here.
GAME_DATA = [f"/Game/PrimalEarth/CoreBlueprints/{name}_PrimalGameData_BP" for name in ("BASE", "COREMEDIA")]
# How the world pulls at a shot.
GRAVITY = -980.0
# A roll of C's `rand`, whose highest is 32767.
ROLLS = (0, 11111, 32767)

# function; what is put in and what comes out; the values it only tests (they share a byte, so a read does not say which);
# what it reads that is not compared; every set of inputs; and the call: `ask(thing, *inputs)` gives the numbers that come out.
Rule = namedtuple("Rule", "function inputs outputs marks unsaid cases ask")
# What a rule is asked of: the object it reads its settings from, with the kind it is of.
Thing = namedtuple("Thing", "package obj kind again parts")


def vector(a, *at):
    out = a.alloc(12, note="a place or a speed")
    a.write(out, struct.pack("<3f", *at))
    return out


def three(a, at):
    return list(struct.unpack("<3f", a.read(at, 12)))


def called(a, held):
    """What a montage, a class or a sound is called, as a number."""
    names = {at: name for name, at in a.assets.items()}
    return [name_number(class_package(names[held]) or names[held]) if held else 0.0]


def yes(a, function, *args):
    return [float(a.call(function, *args, returns="bool"))]


def number(a, function, *args):
    return [a.call(function, *args, returns="float")]


def creature_rules(a, heard, traps):
    def cheers(t, swims):
        a.set(t.parts["moves"], MOVES, "MovementMode", MODES["swims" if swims else "walks"])
        heard["swims"] = swims
        return called(a, a.call(f"{DINO}::GetDinoLevelUpAnimation_Implementation", t.obj))

    def rests(t, roll):
        a.rolls[:] = [roll]
        a.set(t.obj, DINO, "NextAllowedMatingTime", 0.0)
        a.call(f"{DINO}::UpdateNextAllowedMatingTime", t.obj, 0.0)
        return [float(a.get(t.obj, DINO, "NextAllowedMatingTime"))]

    def carries(t, seconds):
        a.set(t.obj, DINO, "BabyGestationProgress", 0.0)
        a.set(t.obj, DINO, "LastUpdatedGestationAtTime", 1000.0 - seconds)
        a.call(f"{DINO}::ServerUpdateGestation", t.obj)
        return [a.get(t.obj, DINO, "BabyGestationProgress")]

    def limp(t):
        for name in ("bInRagdoll", "bIsSleeping"):
            a.set(t.obj, DINO, name, 1)
        return yes(a, f"{BODY}::CanBeDragged", t.obj)

    def trapped(t, trap):
        forces = a.alloc(8, note="whether it closes all the same")
        return [*yes(a, f"{BODY}::CanIgnoreImmobilizationTrap", t.obj, traps[trap], forces), float(a.read(forces, 1)[0])]

    def recovers(t, mode):
        a.set(t.parts["moves"], MOVES, "MovementMode", MODES[mode])
        return yes(a, f"{BODY}::IsValidForStatusRecovery", t.obj)

    def pitches(t):
        a.set(t.parts["moves"], MOVES, "MovementMode", MODES["swims"])
        return yes(a, f"{DINO}::ShouldReplicateRotPitch", t.obj)

    def leaps(t):
        a.set(t.parts["moves"], MOVES, "MovementMode", MODES["walks"])
        return yes(a, f"{BODY}::CanJumpInternal_Implementation", t.obj)

    return [
        Rule(f"{BODY}::CanJumpInternal_Implementation", [], ["may"], ("bPreventJump",), (), [()], leaps),
        Rule(f"{DINO}::GetDinoLevelUpAnimation_Implementation", ["swims"], ["montage"], (), (), [(0,), (1,)], cheers),
        Rule(f"{DINO}::UpdateNextAllowedMatingTime", ["roll"], ["seconds"], (), (), [(r,) for r in ROLLS], rests),
        Rule(f"{DINO}::ServerUpdateGestation", ["seconds"], ["progress"], (), (), [(1.0,)], carries),
        Rule(f"{BODY}::CanBeDragged", [], ["may"], ("bCanBeDragged",), (), [()], limp),
        Rule(f"{BODY}::CanIgnoreImmobilizationTrap", ["trap"], ["ignores", "closes"], ("bForceTriggerIgnoredTraps", "bIgnoreAllImmobilizationTraps", "bPreventImmobilization"), (), [(k,) for k in range(len(traps))], trapped),
        Rule(f"{BODY}::GetWaterSubmergedDepthThreshold", [], ["share"], (), (), [()], lambda t: number(a, f"{BODY}::GetWaterSubmergedDepthThreshold", t.obj)),
        Rule(f"{BODY}::IsValidForStatusRecovery", ["mode"], ["may"], ("bIsWaterDino", "bCanLandOnWater", "bIsAmphibious", "bUseAmphibiousTargeting"), (), [(m,) for m in ("walks", "falls", "swims", "flies")], recovers),
        Rule(f"{DINO}::ShouldReplicateRotPitch", [], ["does"], ("bReplicatePitchWhileSwimming",), (), [()], pitches),
    ]


def step_rules(a, heard):
    def pushed(t, by, power):
        a.set(t.obj, MOVES, "MovementMode", MODES["walks"])
        a.set(t.obj, MOVES, "Velocity", bytes(12))
        a.set(t.obj, MOVES, "PendingImpulseToApply", bytes(12))
        a.call(f"{MOVES}::AddImpulse", t.obj, vector(a, by, 0.0, 0.0), 0, power, 0)
        return [three(a, t.obj + a.layouts.field(MOVES, "PendingImpulseToApply")[0])[0]]

    def starts(t):
        heard["mode"] = 0
        a.set(t.obj, MOVES, "MovementMode", 0)
        a.call(f"{MOVES}::SetDefaultMovementMode", t.obj)
        return [float(heard["mode"])]

    return [
        Rule(f"{MOVES}::AddImpulse", ["by", "power"], ["speed"], (), (), [(by, power) for by in (200.0, 3000.0, 61000.0, 4000000.0) for power in (0.55, 1.0)], pushed),
        Rule(f"{MOVES}::GetJumpZVelocity", [], ["speed"], (), (), [()], lambda t: number(a, f"{MOVES}::GetJumpZVelocity", t.obj)),
        Rule(f"{MOVES}::SetDefaultMovementMode", [], ["mode"], (), (), [()], starts),
    ]


def mind_rules(a, heard, thoughts):
    def runs(t):
        heard["told"] = []
        a.set(t.obj, MIND, "BrainComponent", thoughts)
        a.call(f"{MIND}::RunBehaviorTree", t.obj, 0)
        return heard["told"][:2]
    entries = a.layouts.field(MIND, "AggroEntries")[0]

    def fades(t, factor, since):
        row = a.alloc(0x18, note="whom it is angry at")
        a.write(row + 8, struct.pack("<fid", factor, 0, 1000.0 - since))
        a.write(t.obj + entries, struct.pack("<Qii", row, 1, 1))
        a.call(f"{MIND}::UpdateAggro", t.obj)
        return [a.f32(row + 8) if a.i32(t.obj + entries + 8) else 0.0]
    return [
        Rule(f"{MIND}::UpdateAggro", ["factor", "since"], ["left"], (), (), [(f, s) for f in (0.01, 1.0, -0.01, -1.0) for s in (0.5, 20.0, 5000.0)], fades),
        Rule(f"{MIND}::RunBehaviorTree", [], ["again", "for"], (), (), [()], runs),
        Rule(f"{MIND}::GetAggroNotifyNeighborsRange_Implementation", [], ["reach"], (), (), [()], lambda t: number(a, f"{MIND}::GetAggroNotifyNeighborsRange_Implementation", t.obj)),
    ]


def stat_rules(a, heard):
    def jumps(t):
        heard["spent"] = 0.0
        a.call(f"{STATUS}::OnJumped", t.obj)
        return [heard["spent"]]
    return [Rule(f"{STATUS}::OnJumped", [], ["stamina"], (), (), [()], jumps)]


def shot_rules(a):
    """A shot at a wall and at the ground, fast and slow; and one that rises and one that falls for a tenth of a second."""
    speed = a.layouts.field(SHOT, "Velocity")[0]

    def hits(t, x, z, nx, nz):
        hit = a.alloc(a.layouts.size("FHitResult"), "FHitResult")
        for field in ("Normal", "ImpactNormal"):
            a.set(hit, "FHitResult", field, struct.pack("<3f", nx, 0.0, nz))
        a.write(t.obj + speed, struct.pack("<3f", x, 0.0, z))
        a.call(f"{SHOT}::HandleImpact", t.obj, hit, 0.0, vector(a, 0.0, 0.0, 0.0))
        return three(a, t.obj + speed)

    def flies(t, x, z, seconds):
        out = a.alloc(12, note="its speed after")
        a.call(f"{SHOT}::CalculateVelocity", t.obj, out, vector(a, x, 0.0, z), seconds, 1)
        return three(a, out)
    return [
        Rule(f"{SHOT}::HandleImpact", ["x", "z", "normal.x", "normal.z"], ["x", "y", "z"], (), ("bTriggerBounceImpactNotification",), [(900.0, 0.0, -1.0, 0.0), (900.0, -300.0, 0.0, 1.0), (30.0, -20.0, 0.0, 1.0), (90000.0, -500.0, 0.0, 1.0)], hits),
        Rule(f"{SHOT}::CalculateVelocity", ["x", "z", "seconds"], ["x", "y", "z"], (), (), [(900.0, 600.0, 0.1), (900.0, -600.0, 0.1), (90000.0, 0.0, 0.1)], flies),
    ]


def item_rules(a, heard, owner_bag):
    def worn(t, since):
        heard["worn"] = 0.0
        a.set(t.obj, ITEM, "OwnerInventory", weak(a, owner_bag))
        a.set(t.obj, ITEM, "LastEquippedReduceDurabilityTime", 1000.0 - since)
        a.call(f"{ITEM}::EquippedTick", t.obj, 0.1)
        return [heard["worn"]]
    return [
        Rule(f"{ITEM}::CanDrop", [], ["may"], ("bAllowRemovalFromInventory", "bHideFromInventoryDisplay", "bHideFromRemoteInventoryDisplay"), ("bIsEgg", "bOnlyEquipWhenUnconscious"), [()], lambda t: yes(a, f"{ITEM}::CanDrop", t.obj)),
        Rule(f"{ITEM}::IsDeprecated", [], ["is"], ("bDeprecateItem",), (), [()], lambda t: yes(a, f"{ITEM}::IsDeprecated", t.obj, 0)),
        Rule(f"{ITEM}::IsBlueprintDeprecated", [], ["is"], ("bDeprecateBlueprint",), (), [()], lambda t: yes(a, f"{ITEM}::IsBlueprintDeprecated", t.obj, 0)),
        Rule(f"{ITEM}::EquippedTick", ["since"], ["worn"], (), (), [(0.05,), (1.5,), (900.0,)], worn),
    ]


def crate_rules(a, heard, player):
    def opens(t, level):
        heard["level"] = level
        return yes(a, f"{CRATE}::CanOpen", t.obj, player)

    def loses(t):
        a.set(t.obj, CRATE, "Health", 100000.0)
        a.set(t.obj, CRATE, "MaxHealth", 100000.0)
        a.call(f"{CRATE}::LoseHealth", t.obj)
        return [a.get(t.obj, CRATE, "Health")]

    def begins(t):
        heard["every"] = 0.0
        a.call(f"{CRATE}::StartLosingHealth", t.obj)
        return [heard["every"]]
    return [
        Rule(f"{CRATE}::CanOpen", ["level"], ["may"], (), (), [(n,) for n in (1, 3, 15, 25, 35, 45, 60, 100, 200)], opens),
        Rule(f"{CRATE}::LoseHealth", [], ["left"], (), ("Health", "MaxHealth"), [()], loses),
        Rule(f"{CRATE}::StartLosingHealth", [], ["every"], (), ("Health", "MaxHealth", "IntervalPercentHealthToLose"), [()], begins),
    ]


def data_rules(a):
    listing = a.layouts.field(DATA, "PlayerLevelEngramPoints")[0]

    def points(t, level):
        at = a.call(f"{DATA}::GetPlayerLevelEngramPoints", t.obj)
        return [float(a.i32(a.u64(at) + 4 * level)) if level < a.i32(at + 8) else -1.0]

    def ramp(t, kind, level):
        at = a.call(f"{DATA}::GetLevelExperienceRamp", t.obj, kind)
        return [a.f32(a.u64(at) + 4 * level) if level < a.i32(at + 8) else -1.0]

    def quality(t, rating):
        return [float(a.call(f"{DATA}::GetItemQualityIndex", t.obj, rating, returns="i32"))]
    teams = ("Carnivores_Low", "Carnivores_Medium", "Carnivores_High", "Herbivores_Small", "Herbivores_Medium", "Herbivores_Large", "NobodyAtAll")
    return [
        Rule(f"{DATA}::GetPlayerLevelEngramPoints", ["level"], ["points"], (), (), [(n,) for n in range(0, 220, 3)], points),
        Rule(f"{DATA}::GetLevelExperienceRamp", ["kind", "level"], ["experience"], (), (), [(k, n) for k in range(4) for n in range(0, 600, 7)], ramp),
        Rule(f"{DATA}::GetItemQualityIndex", ["rating"], ["index"], (), (), [(r,) for r in (0.0, 1.0, 1.25, 1.3, 2.5, 2.6, 4.5, 4.6, 7.0, 7.5, 10.0, 10.5, 90.0)], quality),
        Rule(f"{DATA}::GetNamedTargetingTeamIndex", ["team"], ["index"], (), (), [(n,) for n in teams],
             lambda t, name: [float(a.call(f"{DATA}::GetNamedTargetingTeamIndex", t.obj, struct.unpack("<Q", name_bytes(a, name))[0], returns="i32"))]),
    ]


@family("creature_rules")
def creatures_ruled(w, rows):
    """What a creature's own class and what moves it say."""
    asked(w, rows, ("creature",))


@family("rules")
def others_ruled(w, rows):
    """What minds, status components, shots, items, crates and the game data say."""
    asked(w, rows, ("creature mind", "creature stats", "projectile", "item", "structure"))


def asked(w, rows, kinds):
    a, heard = w.ark, {"level": 1}
    # What moves a shot is built as ARK builds it: its constructor says how fast one flies whose class does not.
    a.built_parts = re.compile(BUILT_PARTS.pattern + "|UProjectileMovementComponent|USphereComponent|USceneComponent")
    a.answer(f"{DINO}::BPCanIgnoreImmobilizationTrap", lambda a: 0)
    a.answer("APrimalCharacter::IsSubmerged", lambda a: int(heard.get("swims", 0)))
    a.answer(f"{STATUS}::GetCharacterLevel", lambda a: heard["level"])

    def changed(a):
        heard["spent"] = a.farg(2)
    a.answer(f"{STATUS}::ModifyCurrentStatusValue", changed)
    # Whom a bounce is told, its class says: that is asked of its scripts.
    a.answer("FOnProjectileBounceDelegate_DelegateWrapper", lambda a: None)
    a.answer("UMovementComponent::GetGravityZ", lambda a: GRAVITY)
    a.answer(f"{ITEM}::AddItemDurability", lambda a: heard.update(worn=a.farg(1)))
    a.answer("?InternalSetTimer@FTimerManager@@AEAAXAEBVFTimerUnifiedDelegate@@M_NM1@Z", lambda a: heard.update(every=a.farg(2)))

    def moved(a):
        heard["mode"] = a.arg(1) & 0xFF
    a.answer_all(r"U\w*CharacterMovement\w*::SetMovementMode", lambda m: moved)
    player, survivor = construct(a, "AShooterPlayerController"), construct(a, "AShooterCharacter")
    a.set(survivor, "AShooterCharacter", "MyCharacterStatusComponent", construct(a, STATUS))
    a.answer("AShooterPlayerController::GetPlayerCharacter", lambda a: survivor)
    thoughts = construct(a, "UBehaviorTreeComponent")
    a.set(thoughts, "UBehaviorTreeComponent", "BlackboardComp", construct(a, "UBlackboardComponent"))
    a.answer("AAIController::RunBehaviorTree", lambda a: 1)
    a.answer("?SetValueAsFloat@UBlackboardComponent@@QEAAXAEBVFName@@M@Z", lambda a: heard["told"].append(a.farg(2)))
    a.answer("?SetValueAsBool@UBlackboardComponent@@QEAAXAEBVFName@@_N@Z", lambda a: None)
    owner_bag = construct(a, BAG)
    a.set(owner_bag, BAG, "Outer", w.level)
    a.set(owner_bag, BAG, "World", w.world)
    w.cooked.read(TRAPS)
    traps = [w.blueprint_class(p) for p in TRAPS]

    def creature(native, package):
        who, capsule, moves, kind = w.standing(native, package)
        w.give_status(who, package)
        again = a.between_questions(who)
        yield Thing(package, who, DINO, again, {"moves": moves}), creature_rules(a, heard, traps)
        yield Thing(package, moves, MOVES, again, {}), step_rules(a, heard)

    def plain(kind, some):
        def one(native, package):
            obj = w.thing(native, package)
            yield Thing(package, obj, kind, a.between_questions(obj), {}), some
        return one

    def shot(native, package):
        obj = w.thing(native, package)
        flight = a.get(obj, native, "MovementComp")
        apply(a, flight, SHOT, w.cooked.part_defaults(package, "ProjectileMovementComponent")[1])
        a.set(flight, SHOT, "UpdatedComponent", a.get(obj, native, "RootComponent"))
        yield Thing(package, flight, SHOT, a.between_questions(obj), {}), shot_rules(a)

    def item(native, package):
        obj = w.item(package)
        yield Thing(package, obj, ITEM, a.between_questions(obj), {}), item_rules(a, heard, owner_bag)

    def data(native, package):
        yield Thing(package, w.data, DATA, a.between_questions(w.level), {}), data_rules(a)

    groups = {"creature": creature, "creature mind": plain(MIND, mind_rules(a, heard, thoughts)), "creature stats": plain(STATUS, stat_rules(a, heard)), "projectile": shot, "item": item,
              "structure": plain(CRATE, crate_rules(a, heard, player))}
    listed = [line.rstrip("\n").split("\t") for line in LIST.open() if not line.startswith("#")]
    things = [(groups[r[0]], r[1], r[2]) for r in listed if r[0] in kinds and not r[4] and r[2] == {"structure": CRATE, "creature mind": MIND}.get(r[0], r[2])]
    if "item" in kinds:
        things += [(data, package, DATA) for package in GAME_DATA]
    own = [*creature_rules(a, heard, traps), *step_rules(a, heard)]
    for rule in own if "creature" in kinds else [*mind_rules(a, heard, thoughts), *stat_rules(a, heard), *shot_rules(a), *item_rules(a, heard, owner_bag), *crate_rules(a, heard, player), *data_rules(a)]:
        rows.head(rule.function, rule.inputs, rule.outputs)
    w.cooked.read([package for _, package, _ in things[::rows.some]])

    def one(thing):
        make, package, native = thing
        for of, some in make(native, package):
            for rule in some:
                def ask():
                    with rows.reading(rule.function, package, of.obj, of.kind, marks=rule.marks, unsaid=rule.unsaid):
                        for inputs in rule.cases:
                            of.again()
                            rows.add(rule.function, package, inputs, rule.ask(of, *inputs))
                rows.part(rule.function.split("::")[1], ask)
    rows.each(things, one)

