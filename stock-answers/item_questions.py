"""Numbers of items: what one weighs, how many stack, when it spoils, what a quality roll makes of it, and what it costs."""
import struct

from ark_image import Unanswered
from content_questions import listed
from cooked import class_package
from engine_calls import construct
from questions import dice, family, text_number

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


@family("items", *(f"UPrimalItem::{f}" for f in ("GetItemWeight", "GetMaxItemQuantity", "GetSpoilingTime", "InitNewItem", "calcResourceQuantityRequired")))
def items(w, rows):
    """Every item class: what one weighs, how many stack, when it spoils, what a quality roll makes of it, and what a
    blueprint with that roll asks of each ingredient, by the ingredient's own rule of how its cost grows."""
    a = w.ark
    rows.head("UPrimalItem::GetItemWeight", ["BaseItemWeight"], ["weight"])
    rows.head("UPrimalItem::GetMaxItemQuantity", ["MaxItemQuantity"], ["quantity"])
    rows.head("UPrimalItem::GetSpoilingTime", ["SpoilingTime"], ["seconds"])
    rows.head("UPrimalItem::InitNewItem", ["seed", "quality", "min_random_quality"], ["quality_index", "rating", "durability", *(f"stat.{i}" for i in range(8)), *(f"modifier.{i}" for i in range(8))])
    rows.head("UPrimalItem::calcResourceQuantityRequired", ["ingredient", "base", "quality_index", "rating", "ResourceRequirementRatingScale", "ingredient.ResourceRequirementRatingIncreasePercentage", "ingredient.ResourceRequirementIncreaseRatingPower"], ["quantity"])

    everything = w.items()
    held = weapons_of(w, everything)

    def one(package):
        make_weapon(w, held[package])
        item = w.item(package)
        rows.add("UPrimalItem::GetItemWeight", package, [a.get(item, ITEM, "BaseItemWeight")], [a.call("UPrimalItem::GetItemWeight", item, 1, 0, returns="float")])
        rows.add("UPrimalItem::GetMaxItemQuantity", package, [a.get(item, ITEM, "MaxItemQuantity")], [float(a.call("UPrimalItem::GetMaxItemQuantity", item, w.world, returns="i32"))])
        rows.add("UPrimalItem::GetSpoilingTime", package, [a.get(item, ITEM, "SpoilingTime")], [a.call("UPrimalItem::GetSpoilingTime", item, returns="float")])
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
    up from its class all over again."""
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
        cls = a.u64(at)
        name = a.class_names[cls] if cls else ""
        return f"{name}.{name.rsplit('/', 1)[1]}_C" if name.startswith("/Game/") else name

    everything = listed("item", ITEM)
    w.cooked.read(everything)
    held = weapons_of(w, everything)

    def one(package):
        first = w.default_item(package)
        make_weapon(w, held.get(package))
        for need in w.cooked.defaults(package).get(("BaseCraftingResourceRequirements", 0), {"value": []})["value"]:
            if class_package(need.get("ResourceItemType") or ""):
                w.default_item(class_package(need["ResourceItemType"]))
        item = w.copy(ITEM, first)
        a.set(item, ITEM, "Class", w.blueprint_class(package))
        again = a.between_questions(item)

        def say(how):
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

        with rows.reading(setup, package, item, ITEM, marks=("bCanSlot", "bAllowEquppingItem", "bIsItemSkin", "bItemSkinAllowEquipping", "bUseBPInitializeItem")):
            say("new")
            again()
            a.set(item, ITEM, "bIsBlueprint", 1)
            say("blueprint")
        # Now what the class says is written over the item, so what counts is what is read of the class.
        with rows.reading(setup, package, first, ITEM, marks=("bAllowCustomColors",)):
            again()
            a.set(item, ITEM, "MyItemSkin", w.copy(ITEM, first))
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
    rows.each(everything, one)
