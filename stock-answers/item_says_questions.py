"""What an item is called, when it may be used from a bag, and whom taking an egg angers, asked of ARK's own functions."""
import struct

from content_questions import listed
from engine_calls import construct, weak
from item_questions import ITEM, text_at
from item_use_questions import SURVIVOR as WHO
from questions import family, text_number

NAMED, USABLE, ALERTS = "UPrimalItem::GetItemName", "UPrimalItem::AllowUseInInventory", "UPrimalItem::PickupAlertDinos"
BAG, SURVIVOR, CREATURE = "UPrimalInventoryComponent", "AShooterCharacter", "APrimalDinoCharacter"
# Three of one, a fine one, its blueprint and its recipe; each with the short name and the long one.
STATES = ("three", "fine", "blueprint", "recipe", "coloured")
NAME_FLAGS = ("bIsBlueprint", "bIsItemSkin", "bTekItem", "bUseItemStats", "bNameForceNoStatQualityRank", "bAppendPrimaryColorToName", "bUseBPGetItemName")
# From its owner's own bag, from outside, and both in a bag that lets everything be used.
WAYS = ("own", "outside", "own_any", "outside_any")
# How far from where it was laid it is taken.
FAR = (100.0, 100000.0)


@family("item_says", NAMED, USABLE, ALERTS)
def item_says(w, rows):
    a = w.ark
    rows.head(NAMED, ["how"], ["name"])
    rows.head(USABLE, ["how"], ["may"])
    rows.head(ALERTS, ["laid_away"], ["angers", "by", "for", "reach"])
    a.set_global("GWorldIsSaveGame", b"\0")
    body, _, _, _ = w.standing(SURVIVOR, WHO)
    bag, beast = construct(a, BAG), construct(a, CREATURE)
    a.set(bag, BAG, "bHasCachedOwner", 1)
    a.set(bag, BAG, "CachedOwner", body)
    near, told = a.alloc(8, note="what is near"), {}
    a.write(near, struct.pack("<Q", construct(a, "UPrimitiveComponent")))
    part = a.u64(near)
    a.set(part, "UPrimitiveComponent", "bHasCachedOwner", 1)
    a.set(part, "UPrimitiveComponent", "CachedOwner", beast)

    def around(a):
        """The one creature near by, in the list the function gives."""
        told["reach"] = a.f32(a.arg(2) + 16)
        a.write(a.arg(1), struct.pack("<Qii", near, 1, 1))
        return 1

    def angers(a):
        told.update(angers=1.0, by=a.farg(2), time=a.farg(3))

    def say(at, text):
        chars = a.alloc(2 * len(text) + 2, note="text")
        a.write(chars, text.encode("utf-16-le") + b"\0\0")
        a.write(at, struct.pack("<Qii", chars, len(text) + 1, len(text) + 1))
        return at

    def as_it_was(a):
        """What the script is given to change, unchanged: the scripts are compared with the scripts."""
        return say(a.arg(1), text_at(a, a.arg(2)))

    a.answer("UWorld::OverlapMultiInternalOctree", around)
    a.answer(f"{CREATURE}::SetForcedAggro", angers)
    a.answer("UPrimalItem::GetPrimaryColorName", lambda a: say(a.arg(1), "Red"))
    a.answer("UPrimalItem::BPGetItemName", as_it_was)
    a.answer("UPrimalItem::IsBroken", lambda a: 0)
    a.answer(f"{BAG}::BPAllowUseInInventory", lambda a: 1)
    # The words a name is put together from are made when the first name is asked for, and kept.
    ranked = construct(a, ITEM)
    a.set(ranked, ITEM, "bUseItemStats", 1)
    for blueprint in (0, 1):
        a.set(ranked, ITEM, "bIsBlueprint", blueprint)
        a.call(NAMED, ranked, a.alloc(16, note="the answer"), 1, 0, 0)
    shared = a.keep(bag)

    everything = listed("item", ITEM, mods=True)
    w.cooked.read(everything)

    def one(package):
        item = w.copy(ITEM, w.default_item(package))
        a.set(item, ITEM, "Class", w.blueprint_class(package))
        a.set(item, ITEM, "OwnerInventory", weak(a, bag))
        again = a.between_questions(item, shared)

        def name(state, short):
            again()
            a.set(item, ITEM, "ItemQuantity", 3 if state == "three" else 1)
            a.set(item, ITEM, "ItemQualityIndex", 2 if state == "fine" else 0)
            a.set(item, ITEM, "bIsBlueprint", int(state in ("blueprint", "recipe")))
            a.set(item, ITEM, "bIsEngram", int(state == "recipe"))
            a.set(item, ITEM, "ItemColorID", int(state == "coloured"), 0)
            out = a.alloc(16, note="the answer")
            a.call(NAMED, item, out, 1, int(short), 0)
            rows.add(NAMED, package, [f"{state}:{'short' if short else 'long'}"], [text_number(text_at(a, out))])

        def usable(how):
            again()
            a.set(bag, BAG, "bForceAllowAllUseInInventory", int(how.endswith("_any")))
            a.set(item, ITEM, "bIsBlueprint", 0)
            may = a.call(USABLE, item, int(how.startswith("outside")), 0, 1)
            rows.add(USABLE, package, [how], [float(may & 0xFF)])

        def alerts(far):
            again()
            told.update(angers=0.0, by=0.0, time=0.0, reach=0.0)
            # The creature near by carries the first name the egg calls out.
            tags = a.read(item + a.layouts.field(ITEM, "EggAlertDinosAggroTags")[0], 12)
            at, count = struct.unpack("<Qi", tags)
            a.set(beast, CREATURE, "CustomTag", a.read(at, 8) if count else bytes(8))
            a.set(item, ITEM, "OriginalItemDropLocation", struct.pack("<fff", far, 0.0, 0.0))
            a.call(ALERTS, item, body)
            rows.add(ALERTS, package, [far], [told["angers"], told["by"], told["time"], told["reach"]])

        with rows.reading(NAMED, package, item, ITEM, marks=NAME_FLAGS):
            for state in STATES:
                for short in (False, True):
                    rows.part(f"{state} {short}", lambda: name(state, short))
        with rows.reading(USABLE, package, item, ITEM, marks=("bAllowUseInInventory", "bAllowRemoteUseInInventory")):
            for how in WAYS:
                rows.part(how, lambda: usable(how))
        with rows.reading(ALERTS, package, item, ITEM, marks=("bPickupEggForceAggro",)):
            for far in FAR:
                rows.part(f"alerts {far}", lambda: alerts(far))
    rows.each(everything, one)
