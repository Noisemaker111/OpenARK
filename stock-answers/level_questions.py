"""Levels: what each puts on a creature's stats, what taming makes of them, which level a wild one is placed with, and
the experience the next one costs."""
from questions import dice, family, spread, stats
from world import DINO, STAT_NAMES, STATUS, TRIBE_TEAM

COMPONENT = "UPrimalCharacterStatusComponent"
# A creature has no temperature, fortitude or crafting of its own.
COUNTED = [i for i, n in enumerate(STAT_NAMES) if n not in ("Temperature", "TemperatureFortitude", "CraftingSpeedMultiplier")]
NAMES = [STAT_NAMES[i] for i in COUNTED]
# What a class says of each stat, and of all of them.
EACH = ["MaxStatusValues", "AmountMaxGainedPerLevelUpValue", "AmountMaxGainedPerLevelUpValueTamed", "MaxGainedPerLevelUpValueIsPercent", "CanLevelUpValue", "DontUseValue", "TamingMaxStatAdditions", "TamingMaxStatMultipliers", "MaxLevelUpMultiplier"]
ONCE = ["TamedBaseHealthMultiplier", "ExtraTamedHealthMultiplier", "TheMaxTorporIncreasePerBaseLevel", "TamingIneffectivenessMultiplier", "MaxTamingEffectivenessBaseLevelMultiplier"]


def number(v):
    return f"{v!r}"


def rules(a, dino, status):
    """`<name>=<numbers>` of everything a creature's class says about its stats."""
    said = [f"{f}={','.join(number(a.get(status, STATUS, f, i)) for i in range(12))}" for f in EACH]
    said += [f"{f}={number(a.get(status, STATUS, f))}" for f in ONCE]
    return " ".join([*said, f"ExtraTamedBaseHealthMultiplier={number(a.get(dino, DINO, 'ExtraTamedBaseHealthMultiplier'))}"])


def points(a, status, field="NumberOfLevelUpPointsApplied"):
    return [a.get(status, STATUS, field, i) for i in COUNTED]


def most(a, status):
    now = stats(a, status)
    return [now[i] for i in COUNTED]


@family("levels", f"{COMPONENT}::SetBaseLevel", f"{COMPONENT}::SetTamed", f"{COMPONENT}::ServerApplyLevelUp")
def levels(w, rows):
    """Every creature at three levels: wild, tamed well and badly, and with levels of its owner's in each stat."""
    a = w.ark
    put = [f"points.{n}" for n in NAMES]
    # Where the dice put the levels taming adds.
    grown = [f"gained.{n}" for n in NAMES]
    rows.head(f"{COMPONENT}::SetBaseLevel", ["level", *put], [f"max.{n}" for n in NAMES])
    rows.head(f"{COMPONENT}::SetTamed", ["level", *put, "ineffectiveness", *grown], ["level", *(f"max.{n}" for n in NAMES), *(f"now.{n}" for n in NAMES[:5] if n != "Torpidity")])
    rows.head(f"{COMPONENT}::ServerApplyLevelUp", ["level", *put, "ineffectiveness", *grown, "stat", "times"], ["max"])

    def one(package):
        for level, ineffectiveness in ((5, 0.0), (30, 3.0), (120, 0.25)):
            dino, status = w.creature(package)
            # A server draws nothing, so no animation of its body is playing.
            a.set(a.get(dino, DINO, "Mesh"), "USkeletalMeshComponent", "AnimScriptInstance", 0)
            if level == 5:
                rows.given(f"stats {package}", rules(a, dino, status))
            can = sum(a.get(status, STATUS, "CanLevelUpValue", i) != 0 for i in range(12))
            a.rolls[:] = [(r + level) % can for r in spread(400)] if can else []
            a.call(f"{COMPONENT}::SetBaseLevel", status, level, 0)
            born = points(a, status)
            rows.add(f"{COMPONENT}::SetBaseLevel", package, [level, *born], most(a, status))
            # It is hurt, tired and hungry: half of everything.
            for stat, whole in enumerate(stats(a, status)):
                a.set(status, STATUS, "CurrentStatusValues", whole / 2, stat)
            a.call(f"{COMPONENT}::SetTamed", status, ineffectiveness, 0)
            gained = [now - then for now, then in zip(points(a, status), born)]
            tamed_at = a.get(status, STATUS, "BaseCharacterLevel")
            rows.add(f"{COMPONENT}::SetTamed", package, [level, *born, ineffectiveness, *gained],
                     [float(tamed_at), *most(a, status), *(stats(a, status, "CurrentStatusValues")[i] for i in (0, 1, 3, 4))])
            if level != 120:
                continue
            a.set(dino, DINO, "TargetingTeam", TRIBE_TEAM)
            a.set(status, STATUS, "ExperiencePoints", 1e9)
            for stat in COUNTED:
                if a.get(status, STATUS, "CanLevelUpValue", stat):
                    for _ in range(5):
                        a.call(f"{COMPONENT}::ServerApplyLevelUp", status, stat, 0)
                    rows.add(f"{COMPONENT}::ServerApplyLevelUp", package, [level, *born, ineffectiveness, *gained, stat, 5], [stats(a, status)[stat]])

    rows.each(w.creatures(), one)


@family("wild_levels", "APrimalDinoCharacter::GetRandomBaseLevel")
def wild_levels(w, rows):
    """The level a creature is placed with, before the difficulty raises it."""
    a = w.ark
    rows.head("APrimalDinoCharacter::GetRandomBaseLevel", ["seed"], ["level"])
    entry = "FDinoBaseLevelWeightEntry"

    def one(package):
        dino, _ = w.creature(package)
        at = dino + a.layouts.field(DINO, "DinoBaseLevelWeightEntries")[0]
        first, count = a.u64(at), a.i32(at + 8)
        each = [[a.get(first + k * a.layouts.size(entry), entry, f) for f in ("EntryWeight", "BaseLevelMinRange", "BaseLevelMaxRange")] for k in range(count)]
        rows.given(f"level entries {package}", " ".join(",".join(map(number, e)) for e in each))
        for seed in range(1, 9):
            a.rolls[:] = dice(seed, 2)
            rows.add("APrimalDinoCharacter::GetRandomBaseLevel", package, [seed], [float(a.call("APrimalDinoCharacter::GetRandomBaseLevel", dino, returns="i32"))])

    rows.each(w.creatures(), one)


@family("experience", f"{COMPONENT}::GetExperienceRequiredForNextLevelUp")
def experience(w, rows):
    """The experience each next level takes, for survivors and for each kind of tame."""
    a = w.ark
    rows.head(f"{COMPONENT}::GetExperienceRequiredForNextLevelUp", ["levels_gained"], ["experience"])
    ramps = a.layouts.enum("ELevelExperienceRampType::Type")
    ramp = "FLevelExperienceRamp"

    def one(who):
        at = w.data + a.layouts.field("UPrimalGameData", "LevelExperienceRamps")[0] + ramps[who] * a.layouts.size(ramp) + a.layouts.field(ramp, "ExperiencePointsForLevel")[0]
        rows.given(f"ramp {who}", ",".join(number(a.f32(a.u64(at) + 4 * k)) for k in range(a.i32(at + 8))))
        status = w.made(STATUS, {})
        a.set(status, STATUS, "LevelExperienceRampType", ramps[who])
        costs = []
        while not a.call(f"{COMPONENT}::IsAtMaxLevel", status, returns="bool") and len(costs) < 300:
            costs.append(a.call(f"{COMPONENT}::GetExperienceRequiredForNextLevelUp", status, returns="float"))
            a.set(status, STATUS, "ExtraCharacterLevel", len(costs))
        for gained, cost in enumerate(costs):
            rows.add(f"{COMPONENT}::GetExperienceRequiredForNextLevelUp", who, [gained], [cost])

    rows.each(["Player", "DinoEasy", "DinoMedium", "DinoHard"], one)
