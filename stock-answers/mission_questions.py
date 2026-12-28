"""What a mission pays whoever finishes it, for every mission of the list: hexagons, experience and loot."""
import struct

from ark_image import single
from content_questions import default_object, listed
from cooked import class_package
from questions import dice, family

KIND = "AMissionType"
REWARDS = "AMissionType::GenerateMissionRewardsForPlayer"
SURVIVOR = "AShooterCharacter"
STATUS = "UPrimalCharacterStatusComponent"
# The marks the function tests; the others in their byte it does not.
MARKS = ("bUseBPGenerateMissionRewards", "bAutoRewardXPOnMissionComplete", "bAutoRewardLootOnMissionComplete", "bSetsRandomWithoutReplacement")
# Whether it was done, how many sets of loot, its hexagons, the survivor's level, the server's hexagon and loot settings.
CASES = [(1, 1, None, 60, 1.0, 1.0), (1, 2, 250, 1, 1.0, 1.0), (1, 1, 77, 153, 1.5, 2.0), (1, 3, None, 200, 1.0, 0.5), (1, 0, 0, 25, 1.0, 1.0), (0, 2, None, 60, 1.0, 1.0)]


def named(packages):
    """One number for a row of names, which both sides work out the same way (FNV-1a, its lowest 24 bits)."""
    h = 0x811C9DC5
    for byte in "|".join(packages).encode():
        h = (h ^ byte) * 0x01000193 & 0xFFFFFFFF
    return float(h & 0xFFFFFF)


def passed(a, k):
    """A float handed over past the fourth argument, which is on the stack."""
    return struct.unpack("<f", struct.pack("<I", a.arg(k) & 0xFFFFFFFF))[0]


def missions():
    return listed("mission", KIND) + listed("mission", "AMissionType_ModularMissionBase")


@family("mission_rewards", REWARDS)
def rewards(w, rows):
    a = w.ark
    rows.head(REWARDS, ["done", "sets", "hexagons", "level", "HexagonRewardMultiplier", "SupplyCrateLootQualityMultiplier", "seed"],
              ["hexagons", "experience", "items", "which", "quality", "least_random_quality", "blueprints", "stat_clamps", "never_ground", "quantity"])
    given = {}
    who = a.alloc(a.layouts.size(SURVIVOR), SURVIVOR, zero=False)
    status = a.alloc(a.layouts.size(STATUS), STATUS, zero=False)
    a.set(status, STATUS, "LevelExperienceRampType", 0)
    bag = w.made("UPrimalInventoryComponent", {})
    a.set(bag, "UPrimalInventoryComponent", "World", w.world)
    for field, value in (("Role", 3), ("MyCharacterStatusComponent", status), ("MyInventoryComponent", bag)):
        a.set(who, SURVIVOR, field, value)
    pair, experience, items = a.alloc(16), a.alloc(4), a.alloc(16)
    a.write(pair, struct.pack("<QQ", who, 0))
    plain = w.made("UPrimalItem", {})
    a.answer("AShooterCharacter::GiveHexagons", lambda a: given.update(hexagons=struct.unpack("<i", struct.pack("<I", a.arg(1) & 0xFFFFFFFF))[0]) or 0)
    a.answer(f"{STATUS}::GetCharacterLevel", lambda a: given["level"])
    a.answer(f"{STATUS}::AddExperience", lambda a: given.update(experience=a.farg(1)))

    def new_item(a):
        item = w.copy("UPrimalItem", plain)
        given["offered"] = (a.class_names[a.arg(0)], passed(a, 4), passed(a, 11))
        return item

    def taken(a):
        item = given["item"]
        flag = lambda name: a.get(item, "UPrimalItem", name)
        given["items"].append((*given["offered"], flag("bIsBlueprint"), flag("ItemStatClampsMultiplier"), flag("bForcePreventGrinding"), flag("ItemQuantity")))
        return item

    def told(a):
        given["item"] = a.arg(0)
        return a.arg(1)

    def from_table(a):
        # The place for the answer, whose bag, what, how many, how good.
        given["items"].append((a.class_names[a.arg(2)], passed(a, 4), 0.0, 0, 0.0, 0, a.arg(3) & 0xFFFFFFFF))
        a.write(a.arg(0), bytes(16))
        return a.arg(0)

    # Copying one sets its two marks a bit at a time in memory nobody cleared: what the other bits hold decides nothing.
    entry, marks = "FSupplyCrateItemEntry", a.layouts.field("FSupplyCrateItemEntry", "bForceBlueprint")[0]
    a.hear(f"??0{entry}@@QEAA@AEBU0@@Z", lambda a: a.write(a.arg(0) + marks, bytes(4)), lambda *_: None)
    a.answer("UPrimalItem::AddNewItem", new_item)
    a.answer("UPrimalItem::ClampStats", lambda a: None)
    a.answer("UPrimalItem::GetItemNetInfo", told)
    a.answer("FItemNetInfo::~FItemNetInfo", lambda a: None)
    a.answer("UPrimalInventoryComponent::AddItem", taken)
    a.answer("UVictoryCore::GiveItemToCharacter", from_table)
    # ARK keeps other dice for this one: any place of the list is as likely.
    a.answer("UVictoryCore::RandInt", lambda a: a.rolls.pop(0) % (a.arg(0) & 0xFFFFFFFF))

    def ask(package):
        props = w.cooked.defaults(package)
        for one in props.get(("CustomItemSets", 0), {"value": []})["value"]:
            if chosen := class_package(one.get("ItemSetOverride")):
                default_object(w, "UPrimalSupplyCrateItemSet", chosen)
        obj = default_object(w, w.blueprints.native_class(w.cooked.native(package)), package)
        own = a.get(obj, KIND, "HexagonsOnCompletion")
        again = a.between_questions(obj)
        with rows.reading(REWARDS, package, obj, KIND, marks=MARKS):
            for seed, (done, sets, hexagons, level, more, better) in enumerate(CASES, 1):
                again()
                hexagons = own if hexagons is None else hexagons
                given.clear()
                given.update(level=level, items=[], hexagons=0, experience=0.0)
                a.set(w.mode, "AShooterGameMode", "HexagonRewardMultiplier", more)
                a.set(w.mode, "AShooterGameMode", "SupplyCrateLootQualityMultiplier", better)
                a.write(items, bytes(16))
                a.rolls[:] = dice(seed, 3000)
                a.call(REWARDS, obj, pair, done, experience, items, sets, hexagons)
                got = given["items"]
                total = lambda k: float(single(sum(i[k] for i in got)))
                rows.add(REWARDS, package, [done, sets, hexagons, level, more, better, seed],
                         [float(given["hexagons"]), given["experience"], float(len(got)), named([i[0] for i in got]), *(total(k) for k in range(1, 7))])
    rows.each(missions(), ask)
    a.answer("UVictoryCore::RandInt", lambda a: a.rolls.pop(0))
