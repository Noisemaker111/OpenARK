"""Questions about buffs, for every one of `ark-server-list/content.tsv`."""
import struct

from content_questions import LIST, default_object
from questions import family


def buffs_listed():
    rows = (line.rstrip("\n").split("\t") for line in LIST.open() if not line.startswith("#"))
    return [(r[1], r[2]) for r in rows if r[0] == "buff" and r[3] == "ARK" and not r[4]]


@family("buffs", "APrimalBuff::GetBuffType_Implementation")
def buff_types(w, rows):
    """Good, bad or neither, for every buff there is. One whose script says so is asked through its script."""
    a, function = w.ark, "APrimalBuff::GetBuffType_Implementation"
    rows.head(function, ["asked"], ["type"])
    natives = dict(buffs_listed())

    def ask(package):
        w.blueprint_class(package)
        kind = natives[package]
        scripted = w.cooked.defaults(package).get(("bOverrideBuffType", 0), {"value": False})["value"]
        obj = w.thing(kind, package) if scripted else default_object(w, kind, package)
        with rows.reading(function, package, obj, kind, marks=("bOverrideBuffType",)):
            got = a.call(function, obj)
        rows.add(function, package, ["now"], [float(struct.unpack("<i", struct.pack("<I", got & 0xFFFFFFFF))[0])])
    rows.each(list(natives), ask)
