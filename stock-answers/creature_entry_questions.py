"""Which entry (`UPrimalDinoEntry`) ARK's game data has for a creature: the entry is put in its map as `UPrimalGameData::Initialize`
puts it, by ARK's own map code, and a creature with that name tag is looked up."""
import struct

from content_questions import default_object, listed, name_number
from questions import family

KIND, FINDS = "UPrimalDinoEntry", "UPrimalGameData::GetDinoEntry"
MAP = r".*TMapBase<FName,TSubclassOf<UPrimalDinoEntry>.*::Emplace<.*"


@family("entries", FINDS)
def entries(w, rows):
    a = w.ark
    rows.head(FINDS, ["creature"], ["entry"])
    tag_of = lambda p: w.cooked.defaults(p).get(("DinoNameTag", 0), {"value": ""})["value"]
    has = {}
    for p in w.creatures():
        has.setdefault(tag_of(p).lower(), p)
    everything = listed("creature settings", KIND)
    w.cooked.read(everything)
    put_in = next(n for n in a.by_name if "Emplace" in n and "TSubclassOf<UPrimalDinoEntry>" in n and "TMapBase" in n)
    at, size, *_ = a.layouts.field("UPrimalGameData", "DinoEntryMap")
    empty = a.read(w.data + at, size)
    tag_at = a.layouts.field(KIND, "DinoNameTag")[0]

    def ask(package):
        creature = has.get(tag_of(package).lower())
        entry = default_object(w, KIND, package)
        value, told = a.alloc(8, note="its class"), a.alloc(8, note="what it is told")
        a.write(value, struct.pack("<Q", w.blueprint_class(package)))
        w.default_dino(creature or "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP")
        a.write(w.data + at, empty)
        with rows.reading(FINDS, package, entry, KIND):
            a.call(put_in, w.data + at, entry + tag_at, value)
            a.call(FINDS, w.data, told, w.blueprint_class(creature or "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP"))
            found = a.u64(told)
            rows.add(FINDS, package, [creature or "none"], [name_number(a.class_names[found]) if found else -1.0])

    rows.each(everything, ask)
