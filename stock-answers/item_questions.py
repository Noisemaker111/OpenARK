"""Numbers of items: what one weighs, how many stack, when it spoils, what a quality roll makes of it, and what it costs."""
from ark_image import Unanswered
from cooked import class_package
from engine_calls import construct
from questions import dice, family

ITEM = "UPrimalItem"
# The dice, the quality asked for, and the least of it that the dice may give.
QUALITIES = [(1, 1.0, 0.0), (2, 3.5, 0.0), (3, 8.0, 0.0), (4, 5.0, 2.0)]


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
    held = {p: class_package(w.cooked.defaults(p).get(("WeaponTemplate", 0), {"value": ""})["value"] or "") for p in everything}
    w.cooked.read(sorted({weapon for weapon in held.values() if weapon}))
    # The first weapon of a kind finds what its kind shares and keeps it, so that one is made before any item is asked about.
    for kind in sorted({w.cooked.native(weapon) for weapon in held.values() if weapon}):
        try:
            construct(a, "A" + kind)
        except Unanswered:
            pass  # It is then the reason given for each of its items.

    def one(package):
        weapon = held[package]
        if weapon:
            a.set(w.blueprint_class(weapon), "UClass", "ClassDefaultObject", w.thing("A" + w.cooked.native(weapon), weapon))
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
