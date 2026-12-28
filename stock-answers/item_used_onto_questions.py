"""What using one item on another does to both, asked of ARK's own `UPrimalItem::Used`; and which items ARK keeps when it
loads the bag they were saved in."""
import struct

from content_questions import listed
from engine_calls import construct, weak
from item_onto_questions import BAG, DYE, OTHER, hosts_of
from item_questions import ITEM, make_weapon, weapons_of
from questions import family

USED, LOADED = "UPrimalItem::Used", f"{BAG}::LoadedFromSaveGame"
USED_FLAGS = ("bConsumeItemOnUse", "bPreventConsumeItemOnDrag", "bDragClearDyedItem", "bIsItemSkin", "bUseOnItemWeaponRemoveClipAmmo", "bUseOnItemSetIndexAsDestinationItemCustomData")
LOADED_FLAGS = ("bDeprecateItem", "bDeprecateBlueprint", "bAllowInvalidItemVersion", "bIsMisssionItem")
# One saved long ago, one saved as it is made today, one saved before its class began to ask for a version, a blueprint, one on the hotbar, and one its holder wears.
SAVED = ("old", "new", "before_versions", "blueprint", "on_the_hotbar", "worn")


@family("item_used_onto", USED)
def item_used_onto(w, rows):
    a = w.ark
    rows.head(USED, ["host", "how"], ["spent", "is_its_skin", "colour", "colour_kept", "empties_clip", "is_its_choice", "gives_back"])
    a.set_global("GWorldIsSaveGame", b"\0")
    bag = construct(a, BAG)
    now = {}

    def count(a):
        now["spent"] -= struct.unpack("<i", struct.pack("<I", a.arg(2) & 0xFFFFFFFF))[0]
        return 1

    a.answer(f"{BAG}::IncrementItemTemplateQuantity", count)
    a.answer("UPrimalItem::RemoveClipAmmo", lambda a: now.__setitem__("clip", 1))
    a.answer("UPrimalItem::RemoveWeaponAccessory", lambda a: now.__setitem__("back", 1))
    a.answer("UPrimalItem::UpdatedItem", lambda a: None)
    a.answer("UPrimalItem::GetOwnerActor", lambda a: 0)
    # What a class's own script does is compared with the scripts.
    a.answer_all(r"UPrimalItem::(?:BP|Blueprint|ApplyingSkin)\w+", lambda m: lambda a: 0)
    shared = a.keep(bag)

    everything = listed("item", ITEM, mods=True)
    w.cooked.read(everything)
    everything = [p for p in everything if "U" + (w.cooked.native(p) or "") != DYE]  # A dye has a function of its own.
    hosts = hosts_of(w, everything)
    held = weapons_of(w, sorted({h for each in hosts.values() for h in each} | {OTHER}))

    def one(package):
        first = w.default_item(package)
        item = w.copy(ITEM, first)
        kind = w.blueprint_class(package)
        a.set(item, ITEM, "Class", kind)
        a.set(item, ITEM, "OwnerInventory", weak(a, bag))
        again = a.between_questions(item, shared)

        def onto(host):
            make_weapon(w, held.get(host))
            for how in ("plain", "has_one"):
                again()
                now.update(spent=0, clip=0, back=0)
                under = w.item(host)
                a.set(under, ITEM, "OwnerInventory", weak(a, bag))
                a.set(item, ITEM, "ItemColorID", 5, 2)
                a.set(under, ITEM, "ItemColorID", 7, 2)
                a.set(under, ITEM, "ItemCustomClass", kind if how == "has_one" else 0)
                a.set(under, ITEM, "WeaponAmmoOverrideItemCDO", first if how == "has_one" else 0)
                with rows.reading(USED, package, item, ITEM, marks=USED_FLAGS, unsaid=("UseParticleEffect",)):
                    a.call(USED, item, under, 0)
                rows.add(USED, package, [host, how], [
                    float(now["spent"]), float(a.get(under, ITEM, "ItemSkinTemplate") == kind), float(a.get(under, ITEM, "ItemColorID", 2)), float(a.get(under, ITEM, "PreSkinItemColorID", 2)),
                    float(now["clip"]), float(how == "plain" and a.get(under, ITEM, "ItemCustomClass") == kind), float(now["back"])])

        for host in (*hosts.get(package, ()), OTHER):
            rows.part(f"onto {host}", lambda: onto(host))
    rows.each(everything, one)


@family("item_kept", LOADED)
def item_kept(w, rows):
    a = w.ark
    rows.head(LOADED, ["how"], ["kept"])
    a.set_global("GWorldIsSaveGame", b"\0")
    # No event is on that brings anything back.
    a.set(w.state, "AShooterGameState", "ActiveEventOverrides", construct(a, "UPrimalWorldSettingsEventOverrides"))
    bag, holder = construct(a, BAG), construct(a, "APrimalStructureItemContainer")
    a.set(bag, BAG, "bHasCachedOwner", 1)
    a.set(bag, BAG, "CachedOwner", holder)
    a.set(bag, BAG, "Outer", holder)
    carried = a.alloc(8, note="what is in the bag")
    left = {"out": 0}
    a.answer(f"{BAG}::InitDefaultInventory", lambda a: None)
    a.answer(f"{BAG}::RemoveItem", lambda a: left.__setitem__("out", 1) or 1)
    # How many fit in a stack, whether two are the same one, and what wearing it does are questions of their own.
    a.answer("UPrimalItem::GetMaxItemQuantity", lambda a: 1000000)
    a.answer("UPrimalItem::CheckForInventoryDupes", lambda a: 1)
    a.answer("UPrimalItem::GetCustomItemData", lambda a: 0)
    a.answer("UPrimalItem::EquippedItem", lambda a: None)
    shared = a.keep(bag)

    everything = listed("item", ITEM, mods=True)
    w.cooked.read(everything)

    def one(package):
        item = w.copy(ITEM, w.default_item(package))
        a.set(item, ITEM, "Class", w.blueprint_class(package))
        a.set(item, ITEM, "OwnerInventory", weak(a, bag))
        again = a.between_questions(item, shared)

        def ask(how):
            again()
            left["out"] = 0
            place = "EquippedItems" if how == "worn" else "InventoryItems"
            a.write(carried, struct.pack("<Q", item))
            a.set(bag, BAG, place, struct.pack("<Qii", carried, 1, 1))
            a.set(item, ITEM, "ItemVersion", a.get(item, ITEM, "LastValidItemVersion") & 0xFF if how == "new" else 0)
            if how == "before_versions":
                a.set(item, ITEM, "LastValidItemVersion", 1)
            a.set(item, ITEM, "SlotIndex", 3 if how == "on_the_hotbar" else 0xFFFFFFFF)
            a.set(item, ITEM, "bIsBlueprint", int(how == "blueprint"))
            a.set(item, ITEM, "bEquippedItem", int(how == "worn"))
            a.call(LOADED, bag)
            count = struct.unpack("<Qii", a.read(bag + a.layouts.field(BAG, place)[0], 16))[1]
            rows.add(LOADED, package, [how], [float(count == 1 and not left["out"])])

        with rows.reading(LOADED, package, item, ITEM, marks=LOADED_FLAGS, unsaid=("EggDinoClassToSpawn", "ItemQuantity", "SpoilingTime", "MaxItemQuantity")):
            for how in SAVED:
                rows.part(how, lambda: ask(how))
    rows.each(everything, one)
