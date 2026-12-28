"""What may be dragged onto what, asked of ARK's own code: skins, attachments, soap and dye; and how a thing lies in a bag
that starts with it."""
import struct

from ark_image import Unanswered
from content_questions import listed
from cooked import class_package
from engine_calls import construct, weak
from item_questions import ITEM
from questions import family

STARTS = "UPrimalInventoryComponent::GiveInitialItems"
ONTO, DYES, DYED = "UPrimalItem::CanUseWithItemSource", "UPrimalItem_Dye::CanUseWithItemSource", "UPrimalItem::IsDyed"
BAG = "UPrimalInventoryComponent"
DYE = "UPrimalItem_Dye"
# Something no skin and no attachment is made for.
OTHER = "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Stone"
LISTS = ("ItemSkinUseOnItemClasses", "ItemSkinPreventOnItemClasses", "SupportDragOntoItemClass", "SupportDragOntoItemClasses")
ONTO_FLAGS = ("bIsBlueprint", "bIsMapOverrideItemSkin", "bSupportDragOntoOtherItem", "bUseBPPreventUseOntoItem", "bIsItemSkin", "bPreventDragOntoOtherItemIfSameCustomData", "bDragClearDyedItem")
COLOUR_FLAGS = ("bUseItemColors", "bForceAllowSkinColorization", "bAllowCustomColors")


def hosts_of(w, everything):
    """What each item is made to go on, by its own lists, with those and one more thing read."""
    def classes(package, name):
        said = w.cooked.defaults(package).get((name, 0), {"value": None})["value"]
        return [class_package(c) for c in (said if isinstance(said, list) else [said]) if c and class_package(c)]
    hosts = {}
    for p in everything:
        try:
            hosts[p] = list(dict.fromkeys(h for name in LISTS for h in classes(p, name)[:4]))
        except Unanswered:
            hosts[p] = []  # Asking about the item itself then says what is missing.
    w.cooked.read(sorted({h for each in hosts.values() for h in each} | {OTHER}))
    return hosts


@family("item_onto", ONTO, DYES, DYED, STARTS)
def item_onto(w, rows):
    a = w.ark
    rows.head(ONTO, ["host", "how"], ["may"])
    rows.head(DYES, ["how"], ["may"])
    rows.head(DYED, ["how"], ["is"])
    rows.head(STARTS, ["how"], ["blueprint", "hidden"])
    bag, dye = construct(a, BAG), construct(a, DYE)
    a.set(dye, DYE, "OwnerInventory", weak(a, bag))
    a.set(bag, BAG, "bHasCachedOwner", 1)
    a.set(bag, BAG, "CachedOwner", construct(a, "AShooterCharacter"))
    # What a class's own script says is asked with the scripts.
    for script in ("BPPreventUseOntoItem", "BPSupportUseOntoItem"):
        a.answer(f"UPrimalItem::{script}", lambda a: 0)
    # A bag with one thing in it from the start.
    a.set_global("GWorldIsSaveGame", b"\0")
    new = {"item": 0}
    a.answer("UPrimalItem::AddNewItem", lambda a: new["item"])
    a.answer("UPrimalItem::GetItemNetInfo", lambda a: a.arg(1))
    a.answer("FItemNetInfo::~FItemNetInfo", lambda a: None)
    a.answer(f"{BAG}::AddItem", lambda a: 0)
    starts, one_class = construct(a, BAG), a.alloc(8, note="the class it starts with")
    a.set(starts, BAG, "DefaultInventoryItems", struct.pack("<Qii", one_class, 1, 1))
    shared = a.keep(bag)

    everything = listed("item", None, mods=True)
    w.cooked.read(everything)

    hosts = hosts_of(w, everything)

    def one(package):
        first = w.default_item(package)
        item = w.copy(w.item_kind(package), first)
        a.set(item, ITEM, "Class", w.blueprint_class(package))
        a.set(item, ITEM, "OwnerInventory", weak(a, bag))
        again = a.between_questions(item, shared)

        def onto(host):
            under = w.item(host)
            a.set(under, ITEM, "OwnerInventory", weak(a, bag))
            with rows.reading(ONTO, package, item, ITEM, marks=ONTO_FLAGS):
                rows.add(ONTO, package, [host, "plain"], [float(a.call(ONTO, item, under) & 0xFF)])
                a.set(under, ITEM, "ItemCustomClass", w.blueprint_class(package))
                rows.add(ONTO, package, [host, "wears_one"], [float(a.call(ONTO, item, under) & 0xFF)])
                a.set(under, ITEM, "ItemCustomClass", 0)
                a.set(under, ITEM, "bIsBlueprint", 1)
                rows.add(ONTO, package, [host, "blueprint"], [float(a.call(ONTO, item, under) & 0xFF)])

        def coloured():
            for how in ("plain", "coloured", "blueprint", "under_a_coloured_skin", "under_a_plain_skin"):
                again()
                if how == "coloured":
                    a.set(item, ITEM, "ItemColorID", 5, 2)
                if how == "blueprint":
                    a.set(item, ITEM, "bIsBlueprint", 1)
                if "skin" in how:
                    skin = construct(a, ITEM)
                    a.set(skin, ITEM, "bUseItemColors", int(how == "under_a_coloured_skin"))
                    a.set(item, ITEM, "MyItemSkin", skin)
                    a.set(item, ITEM, "ItemColorID", 5, 2)
                with rows.reading(DYES, package, item, ITEM, marks=COLOUR_FLAGS):
                    rows.add(DYES, package, [how], [float(a.call(DYES, dye, item) & 0xFF)])
                with rows.reading(DYED, package, item, ITEM, marks=COLOUR_FLAGS):
                    rows.add(DYED, package, [how], [float(a.call(DYED, item) & 0xFF)])

        def started():
            new["item"] = item
            for how in ("plain", "as_blueprints", "hidden"):
                again()
                a.write(one_class, struct.pack("<Q", w.blueprint_class(package)))
                a.set(starts, BAG, "bForceInventoryBlueprints", int(how == "as_blueprints"))
                a.set(starts, BAG, "bHideDefaultInventoryItemsFromDisplay", int(how == "hidden"))
                with rows.reading(STARTS, package, item, ITEM, marks=("bForceDisplayInInventory", "bPreventItemBlueprint")):
                    a.call(STARTS, starts, 0)
                rows.add(STARTS, package, [how], [float(a.get(item, ITEM, "bIsBlueprint")), float(a.get(item, ITEM, "bHideFromInventoryDisplay"))])

        rows.part("starts", started)
        for host in (*hosts.get(package, ()), OTHER):
            again()
            rows.part(f"onto {host}", lambda: onto(host))
        rows.part("colours", coloured)
    rows.each(everything, one)
