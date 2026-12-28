"""What the rules of an item's class come to: what it weighs, how many stack, whether and when it spoils, how long it takes
to make and at which bench, what counts as it, whether it wears out, goes into a grinder or up to another ARK, and who may
wear it. Asked of every item of the list; our side answers from the item's cooked class alone."""
import struct

from ark_image import Unanswered
from content_questions import listed
from cooked import class_package
from engine_calls import class_of, construct, name_bytes, weak
from item_questions import ITEM, make_weapon, weapons_of
from questions import family

BAG = "UPrimalInventoryComponent"
RIDDEN = "APrimalDinoCharacter"
FUNCTIONS = ("GetItemWeight", "GetMaxItemQuantity", "GetSpoilingTime", "CanSpoil", "GetTimeToCraftBlueprint", "GetItemStatModifier", "UsesDurability", "CanBeArkTributeItem", "CanCraftInInventory", "AllowEquipItem")
COUNTED, GROUND = "UPrimalInventoryComponent::GetItemTemplateQuantity", "UVictoryCore::IsValidItemForGrinding"


def line_of(w, package):
    """A Blueprint and all it descends from, as our side writes them."""
    out = []
    while package:
        out.append(package)
        above = w.cooked.parent(package)
        if not above:
            out.append(w.cooked.native(package))
        package = above
    return ",".join(out)


@family("item_rules", *(f"{ITEM}::{f}" for f in FUNCTIONS), COUNTED, GROUND)
def item_rules(w, rows):
    a = w.ark
    ask = {f: f"{ITEM}::{f}" for f in FUNCTIONS}
    rows.head(ask["GetItemWeight"], ["how"], ["weight"])
    rows.head(ask["GetMaxItemQuantity"], ["multiplier"], ["quantity"])
    rows.head(ask["GetSpoilingTime"], ["how"], ["seconds"])
    rows.head(ask["CanSpoil"], ["how"], ["may"])
    rows.head(ask["GetTimeToCraftBlueprint"], ["speed"], ["seconds"])
    rows.head(ask["GetItemStatModifier"], ["rolled"], [f"stat.{i}" for i in range(8)])
    rows.head(ask["UsesDurability"], ["how"], ["does"])
    rows.head(ask["CanBeArkTributeItem"], ["how", "cluster"], ["may"])
    rows.head(ask["CanCraftInInventory"], ["bench", "makes", "stands_in", "whose"], ["may"])
    rows.head(ask["AllowEquipItem"], ["wearer", "tag"], ["may"])
    rows.head(COUNTED, ["wanted", "exact"], ["quantity"])
    rows.head(GROUND, ["how"], ["may"])
    cluster = {"on": 0}
    a.answer("AShooterGameState::IsClusterServer", lambda a: cluster["on"])
    owner, wearer, survivor, bag = construct(a, "APrimalStructureItemContainer"), construct(a, RIDDEN), construct(a, "AShooterCharacter"), construct(a, BAG)
    a.set(bag, BAG, "bHasCachedOwner", 1)
    plain_bag, plain_wearer = class_of(a, BAG), class_of(a, RIDDEN)
    a.set(bag, BAG, "CachedOwner", owner)
    shared = a.keep(owner)

    everything = listed("item", None, mods=True)
    w.cooked.read(everything)
    held = weapons_of(w, everything)
    classes = lambda package, name: [class_package(c) for c in w.cooked.defaults(package).get((name, 0), {"value": []})["value"] if c and class_package(c)]
    named = set()
    for p in everything:
        try:
            named |= {c for name in ("CraftingRequiresInventoryComponent", "EquipRequiresExplicitOwnerClasses") for c in classes(p, name) if c.startswith("/Game/")}
        except Unanswered:
            pass  # Asking about the item itself then says what is missing.
    w.cooked.read(sorted(named))

    def one(package):
        first = w.default_item(package)
        make_weapon(w, held.get(package))
        for need in w.cooked.defaults(package).get(("BaseCraftingResourceRequirements", 0), {"value": []})["value"]:
            if class_package(need.get("ResourceItemType") or ""):
                w.default_item(class_package(need["ResourceItemType"]))
        item, mine = w.copy(w.item_kind(package), first), w.blueprint_class(package)
        a.set(item, ITEM, "Class", mine)
        again = a.between_questions(item, shared)
        carried = lambda: a.set(item, ITEM, "OwnerInventory", weak(a, bag))

        def as_blueprint(how):
            if how == "blueprint":
                a.set(item, ITEM, "bIsBlueprint", 1)

        def put(function, inputs, got):
            rows.add(function, package, inputs, [float(got)])

        def weight():
            with rows.reading(ask["GetItemWeight"], package, item, ITEM):
                for how in ("new", "blueprint", "engram"):
                    again()
                    if how != "new":
                        a.set(item, ITEM, {"blueprint": "bIsBlueprint", "engram": "bIsEngram"}[how], 1)
                    put(ask["GetItemWeight"], [how], a.call(ask["GetItemWeight"], item, 1, 0, returns="float"))
            again()
            # Worn as a skin on another of its kind.
            with rows.reading(ask["GetItemWeight"], package, first, ITEM, marks=("bSkinAddWeightToSkinnedItem",)):
                a.set(item, ITEM, "MyItemSkin", first)
                put(ask["GetItemWeight"], ["as_skin"], a.call(ask["GetItemWeight"], item, 1, 0, returns="float"))

        def stack():
            with rows.reading(ask["GetMaxItemQuantity"], package, item, ITEM):
                for multiplier in (1.0, 2.5):
                    again()
                    a.set(w.mode, "AShooterGameMode", "ItemStackSizeMultiplier", multiplier)
                    try:
                        got = a.call(ask["GetMaxItemQuantity"], item, w.world, returns="i32")
                    finally:
                        a.set(w.mode, "AShooterGameMode", "ItemStackSizeMultiplier", 1.0)
                    put(ask["GetMaxItemQuantity"], [multiplier], got)

        def spoiling():
            again()
            with rows.reading(ask["GetSpoilingTime"], package, item, ITEM):
                put(ask["GetSpoilingTime"], ["new"], a.call(ask["GetSpoilingTime"], item, returns="float"))
            with rows.reading(ask["CanSpoil"], package, item, ITEM):
                for how in ("new", "blueprint"):
                    again()
                    carried()
                    as_blueprint(how)
                    put(ask["CanSpoil"], [how], a.call(ask["CanSpoil"], item) & 0xFF)

        def making():
            with rows.reading(ask["GetTimeToCraftBlueprint"], package, item, ITEM):
                for speed in (1.0, 4.0):
                    again()
                    carried()
                    a.set(bag, BAG, "bFreeCraftingMode", 0)
                    a.set(bag, BAG, "CraftingItemSpeed", speed)
                    put(ask["GetTimeToCraftBlueprint"], [speed], a.call(ask["GetTimeToCraftBlueprint"], item, returns="float"))

        def stats():
            with rows.reading(ask["GetItemStatModifier"], package, item, ITEM):
                for rolled in (0, 1000, 60000):
                    again()
                    for i in range(8):
                        a.set(item, ITEM, "ItemStatValues", rolled, i)
                    rows.add(ask["GetItemStatModifier"], package, [rolled], [a.call(ask["GetItemStatModifier"], item, i, returns="float") for i in range(8)])

        def wearing_out():
            again()
            with rows.reading(ask["UsesDurability"], package, item, ITEM, marks=("bUseItemDurability", "bIsEgg")):
                put(ask["UsesDurability"], ["new"], a.call(ask["UsesDurability"], item) & 0xFF)

        def uploading():
            with rows.reading(ask["CanBeArkTributeItem"], package, item, ITEM, marks=("bPreventUpload", "bUseBPPreventUpload", "bCanBeArkTributeItem")):
                for how in ("new", "blueprint"):
                    for cluster["on"] in (0, 1):
                        again()
                        carried()
                        as_blueprint(how)
                        put(ask["CanBeArkTributeItem"], [how, cluster["on"]], a.call(ask["CanBeArkTributeItem"], item) & 0xFF)

        def bench():
            benches = classes(package, "CraftingRequiresInventoryComponent")
            cases = [("none", 1, "", "bench"), ("none", 0, "", "bench")] + [(b, 1, "", "bench") for b in benches] + [("none", 1, b, whose) for b in benches for whose in ("bench", "creature", "survivor")]
            with rows.reading(ask["CanCraftInInventory"], package, item, ITEM):
                for of, makes, stands_in, whose in cases:
                    again()
                    a.set(bag, BAG, "Class", plain_bag if of == "none" else w.blueprint_class(of))
                    a.set(bag, BAG, "bFreeCraftingMode", 0)
                    a.set(bag, BAG, "bCraftingEnabled", makes)
                    # Whoever makes things by hand has the extended way of making them, and a bench has not.
                    a.set(bag, BAG, "bUseExtendedCharacterCraftingFunctionality", int(whose != "bench"))
                    a.set(bag, BAG, "CachedOwner", {"bench": owner, "creature": wearer, "survivor": survivor}[whose])
                    if stands_in:
                        named = a.alloc(8, note="the benches it stands in for")
                        a.write(named, struct.pack("<Q", w.blueprint_class(stands_in)))
                        a.set(bag, BAG, "ForceAllowCraftingForInventoryComponents", struct.pack("<Qii", named, 1, 1))
                    put(ask["CanCraftInInventory"], [of if of == "none" else line_of(w, of), makes, stands_in or "none", whose], a.call(ask["CanCraftInInventory"], item, bag) & 0xFF)

        def wearing():
            wearers = classes(package, "EquipRequiresExplicitOwnerClasses")
            tags = w.cooked.defaults(package).get(("EquipRequiresExplicitOwnerTags", 0), {"value": []})["value"]
            cases = [("none", "none")] + [(c, "none") for c in wearers if c.startswith("/Game/")] + [("none", t) for t in tags if t and t != "None"]
            with rows.reading(ask["AllowEquipItem"], package, item, ITEM, marks=("bAllowEquppingItem", "bOnlyEquipWhenUnconscious")):
                for of, tag in cases:
                    again()
                    a.set(wearer, RIDDEN, "Class", plain_wearer if of == "none" else w.blueprint_class(of))
                    a.set(wearer, RIDDEN, "CustomTag", name_bytes(a, tag))
                    a.set(bag, BAG, "CachedOwner", wearer)
                    # A new one has its durability rolled later; one with none is broken, and nobody wears that.
                    a.set(item, ITEM, "ItemDurability", 50.0)
                    a.set(bag, BAG, "bCanEquipItems", 1)
                    put(ask["AllowEquipItem"], [of if of == "none" else line_of(w, of), tag.replace(" ", "_")], a.call(ask["AllowEquipItem"], item, bag) & 0xFF)

        def counting():
            above = w.cooked.parent(package)
            with rows.reading(COUNTED, package, item, ITEM, marks=("bOverrideExactClassCraftingRequirement",)):
                for wanted in (package, above):
                    for exact in (0, 1):
                        if not wanted:
                            continue
                        again()
                        inside = a.alloc(8, note="what is in it")
                        a.write(inside, struct.pack("<Q", item))
                        a.set(bag, BAG, "InventoryItems", struct.pack("<Qii", inside, 1, 1))
                        put(COUNTED, [wanted, exact], a.call(COUNTED, bag, w.blueprint_class(wanted), 0, 0, 0, exact, 0, returns="i32"))

        def grinding():
            with rows.reading(GROUND, package, item, ITEM, marks=("bCanBeBlueprint", "bForceAllowGrinding", "bForcePreventGrinding")):
                for how in ("new", "blueprint"):
                    again()
                    as_blueprint(how)
                    put(GROUND, [how], a.call(GROUND, item, 0) & 0xFF)

        for name, part in (("GetItemWeight", weight), ("GetMaxItemQuantity", stack), ("CanSpoil", spoiling), ("GetTimeToCraftBlueprint", making), ("GetItemStatModifier", stats), ("UsesDurability", wearing_out),
                           ("CanBeArkTributeItem", uploading), ("CanCraftInInventory", bench), ("AllowEquipItem", wearing), ("GetItemTemplateQuantity", counting), ("IsValidItemForGrinding", grinding)):
            rows.part(name, part)
    rows.each(everything, one)
