"""Items: what a quality roll makes of one and what it then costs, and how each is set up from its class."""
import struct

from ark_image import Unanswered
from content_questions import listed
from cooked import class_package
from engine_calls import construct
from questions import dice, family, text_number
from world import GAME_DATA

ITEM = "UPrimalItem"
# The dice, the quality asked for, and the least of it that the dice may give.
QUALITIES = [(1, 1.0, 0.0), (2, 3.5, 0.0), (3, 8.0, 0.0), (4, 5.0, 2.0)]


def weapons_of(w, items):
    """The weapon class each item is in the hand, or nothing."""
    held = {}
    for p in items:
        try:
            held[p] = class_package(w.cooked.defaults(p).get(("WeaponTemplate", 0), {"value": ""})["value"] or "")
        except Unanswered:
            held[p] = ""  # Asking about the item itself then says what is missing.
    w.cooked.read(sorted({weapon for weapon in held.values() if weapon}))
    # The first weapon of a kind finds what its kind shares and keeps it, so that one is made before any item is asked about.
    for kind in sorted({w.cooked.native(weapon) for weapon in held.values() if weapon}):
        try:
            construct(w.ark, "A" + kind)
        except Unanswered:
            pass  # It is then the reason given for each of its items.
    return held


def make_weapon(w, weapon):
    if weapon:
        w.ark.set(w.blueprint_class(weapon), "UClass", "ClassDefaultObject", w.thing("A" + w.cooked.native(weapon), weapon))


@family("items", *(f"UPrimalItem::{f}" for f in ("InitNewItem", "calcResourceQuantityRequired")))
def items(w, rows):
    """Every item class: what a quality roll makes of it, and what a blueprint with that roll asks of each ingredient, by the
    ingredient's own rule of how its cost grows."""
    a = w.ark
    rows.head("UPrimalItem::InitNewItem", ["seed", "quality", "min_random_quality"], ["quality_index", "rating", "durability", *(f"stat.{i}" for i in range(8)), *(f"modifier.{i}" for i in range(8))])
    rows.head("UPrimalItem::calcResourceQuantityRequired", ["ingredient", "base", "quality_index", "rating", "ResourceRequirementRatingScale", "ingredient.ResourceRequirementRatingIncreasePercentage", "ingredient.ResourceRequirementIncreaseRatingPower"], ["quantity"])

    everything = w.items()
    held = weapons_of(w, everything)

    def one(package):
        make_weapon(w, held[package])
        item = w.item(package)
        infos = item + a.layouts.field(ITEM, "ItemStatInfos")[0]
        if not a.get(item, ITEM, "bUseItemStats") or not any(a.get(infos + i * a.layouts.size("FItemStatInfo"), "FItemStatInfo", "bUsed") for i in range(8)):
            return
        recipe = w.cooked.defaults(package).get(("BaseCraftingResourceRequirements", 0), {"value": []})["value"]
        for seed, quality, least in QUALITIES:
            fresh = w.item(package)
            a.rolls[:] = dice(seed, 24)
            a.call("UPrimalItem::InitNewItem", fresh, quality, 0, 0.0, least)
            stat = [float(a.get(fresh, ITEM, "ItemStatValues", i)) for i in range(8)]
            grown = [a.call("UPrimalItem::GetItemStatModifier", fresh, i, returns="float") for i in range(8)]
            index, rating = a.get(fresh, ITEM, "ItemQualityIndex"), a.get(fresh, ITEM, "ItemRating")
            rows.add("UPrimalItem::InitNewItem", package, [seed, quality, least], [float(index), rating, a.get(fresh, ITEM, "ItemDurability"), *stat, *grown])
            a.set(fresh, ITEM, "bIsBlueprint", 1)
            for need in recipe:
                of = class_package(need["ResourceItemType"])
                first = w.default_item(of)
                base = float(need["BaseResourceRequirement"])
                rows.add("UPrimalItem::calcResourceQuantityRequired", package, [of, base, index, rating, a.get(fresh, ITEM, "ResourceRequirementRatingScale"), *(a.get(first, ITEM, f"ResourceRequirement{f}") for f in ("RatingIncreasePercentage", "IncreaseRatingPower"))],
                         [float(a.call("UPrimalItem::calcResourceQuantityRequired", fresh, w.blueprint_class(of), base, 0, 1) & 0xFFFF)])

    rows.each(everything, one)


def text_at(a, at):
    """The FString at an address."""
    chars, count = a.u64(at), int.from_bytes(a.read(at + 8, 4), "little")
    return a.read(chars, 2 * (count - 1)).decode("utf-16-le") if count > 1 else ""


@family("item_setup", *(f"UPrimalItem::{f}" for f in ("InitializeItem", "GetStructureToBuild", "GetEngramRequirementLevel")))
def item_setup(w, rows):
    """What a class makes of its item: a new one, a blueprint of it, and one whose skin was just taken off, which ARK sets
    up from its class all over again. A skin is also asked on what it is made for, and one a map puts on, on that map."""
    a, setup = w.ark, "UPrimalItem::InitializeItem"
    rows.head(setup, ["how"], ["name", "description", "folders", "weapon", "takes_colours", "coloured_parts", "slots", "equips", "spoils_in", "never_ground", "recipe"])
    rows.head("UPrimalItem::GetStructureToBuild", ["how"], ["structure"])
    rows.head("UPrimalItem::GetEngramRequirementLevel", ["asked"], ["level"])
    a.set_global("GWorldIsSaveGame", b"\0")
    a.set_global("TempOwnerInventory", bytes(8))
    asks = {"level": 0}
    a.answer("UPrimalGameData::GetEngramRequirementLevel", lambda a: asks["level"])
    place = lambda name: a.layouts.field(ITEM, name)[0]

    def class_at(at):
        """The class pointed at, in small letters: the engine's names have no case, and a mod's file and class are not always spelled alike."""
        cls = a.u64(at)
        name = a.class_names[cls] if cls else ""
        return (f"{name}.{name.rsplit('/', 1)[1]}_C" if name.startswith("/Game/") else name).lower()

    everything = listed("item", None, mods=True)
    w.cooked.read(everything)
    # What each skin goes on, and which map puts it on what.
    value = lambda package, name: w.cooked.defaults(package).get((name, 0), {"value": []})["value"] or []
    worn_on, put_on = {}, {}
    for (name, _), prop in w.cooked.defaults(GAME_DATA).items():
        for each in prop["value"] if name == "PerMapItemOverrides" else ():
            put_on.setdefault(class_package(each["BaseSkinToUse"]), []).append((each["MapName"], class_package(each["Item"])))
    for p in everything:
        try:
            worn_on[p] = [class_package(c) for c in value(p, "ItemSkinUseOnItemClasses") if c and class_package(c)][:3]
        except Unanswered:
            pass  # Asking about the item itself then says what is missing.
    w.cooked.read(sorted({h for hosts in worn_on.values() for h in hosts} | {h for hosts in put_on.values() for _, h in hosts}))
    held = weapons_of(w, everything)
    held.update(weapons_of(w, sorted({h for hosts in (*worn_on.values(), *put_on.values()) for h in (x if isinstance(x, str) else x[1] for x in hosts)} - held.keys())))
    # The skin an item is given is made while it is set up, in the package of things that are never saved.
    a.set_global("GObjTransientPkg", struct.pack("<Q", a.alloc(a.layouts.size("UPackage"), "UPackage", keep=True)))
    skin = {}
    a.answer("ConstructObject<UBoxComponent>", lambda a: skin["made"])
    # A class's own script is compared with the scripts.
    a.answer_all(r"UPrimalItem::(?:BPPreInitializeItem|BPPostInitializeItem|ApplyingSkinOntoItem|RemovedSkinFromItem)", lambda m: lambda a: None)

    def ingredients(package):
        for need in w.cooked.defaults(package).get(("BaseCraftingResourceRequirements", 0), {"value": []})["value"]:
            if class_package(need.get("ResourceItemType") or ""):
                w.default_item(class_package(need["ResourceItemType"]))

    def one(package):
        first = w.default_item(package)
        make_weapon(w, held.get(package))
        ingredients(package)
        item = w.copy(w.item_kind(package), first)
        a.set(item, ITEM, "Class", w.blueprint_class(package))
        again = a.between_questions(item)

        def say(how, item=item):
            a.call(setup, item, 1, w.world)
            count = int.from_bytes(a.read(item + place("ItemFolderPath") + 8, 4), "little")
            folders = [text_at(a, a.u64(item + place("ItemFolderPath")) + 16 * i) for i in range(count)]
            parts = sum(1 << i for i in range(6) if a.get(item, ITEM, "bUseItemColor", i))
            list_at = lambda name: struct.unpack("<Qi", a.read(item + place(name), 12))
            needs, costs = list_at("BaseCraftingResourceRequirements"), list_at("CraftingResourceRequirements")
            recipe = [f"{class_at(needs[0] + 24 * i + 8)}*{int.from_bytes(a.read(costs[0] + 2 * i, 2), 'little')}" for i in range(needs[1])]
            rows.add(setup, package, [how], [
                text_number(text_at(a, item + place("DescriptiveNameBase"))), text_number(text_at(a, item + place("ItemDescription"))), text_number("|".join(folders)),
                text_number(class_at(item + place("WeaponTemplate"))), float(a.get(item, ITEM, "bAllowCustomColors")), float(parts),
                *(float(a.get(item, ITEM, n)) for n in ("bCanSlot", "bAllowEquppingItem", "SpoilingTime", "bForcePreventGrinding")), text_number("|".join(recipe))])

        with rows.reading(setup, package, item, ITEM, marks=("bCanSlot", "bAllowEquppingItem", "bIsItemSkin", "bItemSkinAllowEquipping"), unsaid=("bUseBPInitializeItem",)):
            say("new")
            again()
            a.set(item, ITEM, "bIsBlueprint", 1)
            say("blueprint")
        # Now what the class says is written over the item, so what counts is what is read of the class.
        with rows.reading(setup, package, first, ITEM, marks=("bAllowCustomColors",)):
            again()
            a.set(item, ITEM, "MyItemSkin", w.copy(w.item_kind(package), first))
            say("without_skin")
        again()
        with rows.reading("UPrimalItem::GetStructureToBuild", package, item, ITEM):
            built = a.alloc(8, note="the answer")
            a.call("UPrimalItem::GetStructureToBuild", item, built)
        rows.add("UPrimalItem::GetStructureToBuild", package, ["new"], [text_number(class_at(built))])
        with rows.reading("UPrimalItem::GetEngramRequirementLevel", package, item, ITEM):
            for asks["level"] in (0, 7):
                got = a.call("UPrimalItem::GetEngramRequirementLevel", item, returns="i32")
                rows.add("UPrimalItem::GetEngramRequirementLevel", package, [asks["level"]], [float(got)])

        def dressed(how, host):
            ingredients(host)
            make_weapon(w, held.get(host))
            under = w.item(host)
            skin["made"] = w.copy(w.item_kind(package), first)
            a.set(skin["made"], ITEM, "Class", w.blueprint_class(package))
            if how == "on":
                a.set(under, ITEM, "ItemSkinTemplate", w.blueprint_class(package))
            with rows.reading(setup, package, skin["made"], ITEM, marks=("bItemSkinKeepOriginalWeaponTemplate", "bItemSkinKeepOriginalIcon", "bItemSkinKeepOriginalItemName", "bItemSkinKeepOriginalDescription")):
                say(f"{how}:{w.map_name}:{host}", under)
            built = a.alloc(8, note="the answer")
            with rows.reading("UPrimalItem::GetStructureToBuild", package, skin["made"], ITEM, marks=("bMapOverrideItemSkinKeepOriginalStructureToBuild",)):
                a.call("UPrimalItem::GetStructureToBuild", under, built)
            rows.add("UPrimalItem::GetStructureToBuild", package, [f"{how}:{w.map_name}:{host}"], [text_number(class_at(built))])

        for host in worn_on.get(package, ()):
            rows.part(f"on {host}", lambda: dressed("on", host))
        try:
            for w.map_name, host in put_on.get(package, ())[:3]:
                rows.part(f"map {host}", lambda: dressed("map", host))
        finally:
            w.map_name = "TheIsland"
    rows.each(everything, one)
