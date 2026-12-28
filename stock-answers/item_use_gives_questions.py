"""What using an item does, asked of ARK's own `UPrimalItem::Use`: what its user's body gets, the item and the buff it hands
over, how much of it is spent, and how worn or full it is afterwards."""
import struct

from content_questions import listed
from cooked import class_package
from engine_calls import construct, weak
from item_questions import ITEM, make_weapon, weapons_of
from item_use_questions import BAG, BODY, PLAYER, STATUS, SURVIVOR
from questions import family, text_number

USE = "UPrimalItem::Use"
CREATURE, DODO = "APrimalDinoCharacter", "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP"
# A plain item in a survivor's hand; a fine, half-worn one; one used in the water; one a creature brought down eats.
WAYS = ("plain", "fine", "in_water", "by_creature")
OUT = ["changes", "status", "amount", "speed", "at_once", "goes_on", "sets", "label", "replaces", "most", "sets_extra", "stops_near", "gives", "gives_like_it", "buff", "animation", "spent", "wear", "fills", "eats", "affinity"]
# The yes-or-no values a use tests and whose outcome is compared.
FLAGS = {"bIsBlueprint", "bUseSpawnActor", "bConsumeItemOnUse", "bGiveItemWhenUsedCopyItemStats", "bForceUseItemAddCharacterStatsOnDinos", "bUseScaleStatEffectivenessByDurability", "bUseInWaterRestoreDurability", "bUseInAirRestoreDurability"}
# Looked at on the way, and told by other questions or not at all.
UNSAID = ("UseItemSound", "UseParticleEffect", "WeaponTemplate", "UseSpawnActorClass", "UseUnlocksEmoteName", "SlotIndex", "ItemQuantity", "UseSpawnActorLocOffset", "bUseSpawnActor")


def real(a, k):
    return struct.unpack("<f", struct.pack("<I", a.arg(k) & 0xFFFFFFFF))[0]


@family("item_use_gives", USE)
def item_use_gives(w, rows):
    a = w.ark
    rows.head(USE, ["how", "change"], OUT)
    a.set_global("GWorldIsSaveGame", b"\0")
    body, _, moves, moves_kind = w.standing(BODY, SURVIVOR)
    beast, _, _, _ = w.standing(CREATURE, DODO)
    bag, player = construct(a, BAG), construct(a, PLAYER)
    parts = {}
    for who, kind in ((body, BODY), (beast, CREATURE)):
        status = parts[who] = construct(a, STATUS)
        a.set(who, kind, "MyCharacterStatusComponent", status)
        a.set(who, kind, "MyInventoryComponent", bag)
        for i in range(12):
            a.set(status, STATUS, "MaxStatusValues", 100.0 + 10 * i, i)
            a.set(status, STATUS, "CurrentStatusValues", 50.0 + i, i)
    a.set(player, PLAYER, "Pawn", body)
    a.set(body, BODY, "Controller", player)
    a.set(bag, BAG, "bHasCachedOwner", 1)
    a.set(beast, CREATURE, "bIsSleeping", 1)
    a.set(beast, CREATURE, "bCanBeTamed", 1)
    a.set(beast, CREATURE, "TargetingTeam", 0)
    a.set(beast, CREATURE, "RequiredTameAffinity", 1000.0)

    now = {}

    def fresh():
        now.update(changes=[], gives="", buff="", animation="", spent=0, wear=0.0, fills=0, eats=0, like=0)

    def named(cls):
        return a.class_names.get(cls, "") if cls else ""

    def at_once(a):
        now["changes"].append([float(a.arg(1) & 0xFF), a.farg(2), 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 12.0])

    def over_time(a):
        flag = lambda k: float(a.arg(k) & 0xFF != 0)
        label = struct.unpack("<i", struct.pack("<I", a.arg(6) & 0xFFFFFFFF))[0]
        if a.farg(2) != 0.0:  # ARK's function itself starts with leaving nothing to add alone.
            now["changes"].append([float(a.arg(1) & 0xFF), a.farg(2), a.farg(3), 0.0, flag(4), flag(5), float(label), flag(7), real(a, 8), flag(9), float(a.arg(10) & 0xFF)])

    def gets(a):
        now["gives"] = named(a.arg(0))
        return given

    def durability(a):
        if a.farg(1) > 0.0:
            now["fills"] = 1
        else:
            now["wear"] += a.farg(1)

    def count(a):
        now["spent"] -= struct.unpack("<i", struct.pack("<I", a.arg(2) & 0xFFFFFFFF))[0]
        return 1

    def buff(a):
        now["buff"] = named(a.u64(a.arg(0) + 0x10))
        return 0

    def plays(a):
        now["animation"] = a.label(a.arg(1))
        return 0.0

    a.answer(f"{STATUS}::ModifyCurrentStatusValue", at_once)
    a.answer(f"{STATUS}::AddStatusValueModifier", over_time)
    a.answer("UPrimalItem::AddNewItem", gets)
    a.answer("UPrimalItem::GetItemNetInfo", lambda a: a.arg(1))
    a.answer("FItemNetInfo::~FItemNetInfo", lambda a: None)
    a.answer(f"{BAG}::AddItem", lambda a: 0)
    a.answer("UPrimalItem::AddItemDurability", durability)
    a.answer(f"{BAG}::IncrementItemTemplateQuantity", count)
    a.answer("APrimalBuff::AddBuff", buff)
    a.answer("APrimalCharacter::PlayAnimEx", plays)
    a.answer("APrimalCharacter::NetPlaySoundOnCharacter", lambda a: None)
    a.answer(f"{PLAYER}::ClientPlayLocalSound", lambda a: None)
    a.answer(f"{CREATURE}::ConsumeInventoryFoodItem", lambda a: now.__setitem__("eats", 1) or 0)
    a.answer(f"{BAG}::NotifyClientsItemStatus", lambda a: None)
    a.answer("APrimalCharacter::InventoryItemUsed", lambda a: None)
    # Whether it may be used is a question of its own, and scripts are compared with the scripts.
    a.answer("UPrimalItem::CanUse", lambda a: 1)
    a.answer_all(r"UPrimalItem::(?:BP|Blueprint)\w+", lambda m: lambda a: 0)
    # Putting a weapon in the hand is asked of the weapon.
    a.answer("AShooterCharacter::GiveDefaultWeapon", lambda a: None)
    way = {"now": ""}
    # What it puts into the world is made, or cannot be.
    a.answer("UPrimalItem::CanSpawnOverWater", lambda a: int(way["now"] == "made"))
    a.answer("UGameplayStatics::BeginSpawningActorFromClass", lambda a: made if way["now"] == "made" else 0)
    a.answer("UGameplayStatics::FinishSpawningActor", lambda a: a.arg(0))
    made = construct(a, "AActor")
    a.answer("UPrimalItem::IsOwnerInNoPainWater", lambda a: int(way["now"] == "in_water"))
    a.answer("AShooterCharacter::IsSubmerged", lambda a: int(way["now"] == "in_water"))
    a.answer("APrimalCharacter::IsSubmerged", lambda a: int(way["now"] == "in_water"))
    shared = a.keep(body)

    everything = listed("item", None, mods=True)
    w.cooked.read(everything)
    held = weapons_of(w, everything)

    def one(package):
        nonlocal given
        first = w.default_item(package)
        make_weapon(w, held.get(package))
        values = w.cooked.defaults(package)
        # The buff's class needs its default object, which ARK asks to add it.
        gives = class_package(values.get(("BuffToGiveOwnerCharacter", 0), {"value": ""})["value"] or "")
        if gives:
            a.set(w.blueprint_class(gives), "UClass", "ClassDefaultObject", w.thing("A" + w.cooked.native(gives), gives))
        handed = class_package(values.get(("GiveItemWhenUsed", 0), {"value": ""})["value"] or "")
        if handed:
            w.default_item(handed)
        given = construct(a, ITEM)
        item = w.copy(w.item_kind(package), first)
        a.set(item, ITEM, "Class", w.blueprint_class(package))
        if handed:
            a.set(item, ITEM, "GiveItemWhenUsed", w.blueprint_class(handed))
        a.set(item, ITEM, "OwnerInventory", weak(a, bag))
        again = a.between_questions(item, shared)

        def ask(how):
            again()
            fresh()
            way["now"] = how
            who = beast if how == "by_creature" else body
            for owner in ("CachedOwner", "Outer"):
                a.set(bag, BAG, owner, who)
            a.set(item, ITEM, "ItemDurability", 30.0)
            if how == "fine":
                a.set(item, ITEM, "ItemStatValues", 500, 0)
            with rows.reading(USE, package, item, ITEM, marks=FLAGS, unsaid=UNSAID):
                a.call(USE, item, int(who == beast))  # From a creature's bag its rider uses it.
            like = float(how == "fine" and bool(now["gives"]) and a.get(given, ITEM, "ItemStatValues", 0) == 500)
            rest = [text_number(now["gives"].lower()), like, text_number(now["buff"].lower()), float(bool(now["animation"])), float(now["spent"]), now["wear"], float(now["fills"]), float(now["eats"]),
                    a.get(beast, CREATURE, "CurrentTameAffinity") if who == beast else 0.0]
            changes = now["changes"] or [[0.0] * 11]
            for k, change in enumerate(changes):
                rows.add(USE, package, [how, k], [float(len(now["changes"])), *change, *rest])

        for how in (*WAYS, *(("made",) if (values.get(("bUseSpawnActor", 0)) or {"value": False})["value"] else ())):
            rows.part(how, lambda: ask(how))
    given = 0
    rows.each(everything, one)
