"""Native interface maps as ordered by the executable's UClass registration."""
import struct

from ark_image import Unanswered


def registered_interfaces():
    from registry import Registry
    registry = Registry()
    return interface_table(registry.a, registry.all_classes())


def interface_table(a, classes):
    """Keep the ordered interface declarations with relocatable class identities."""
    names = {address: name for name, address in classes.items()}
    off, width, *_ = a.layouts.field("UClass", "Interfaces")
    kind = "FImplementedInterface"
    stride = a.layouts.size(kind)
    rows = {}
    for name, cls in classes.items():
        data, count, capacity = struct.unpack("<Qii", a.read(cls + off, width))
        if not 0 <= count <= capacity or (capacity and not data):
            raise Unanswered("invalid registered interfaces for " + name)
        entries = []
        for index in range(count):
            item = data + index * stride
            target = a.get(item, kind, "Class")
            if target not in names:
                raise Unanswered("unregistered interface on " + name)
            entries.append((names[target], a.get(item, kind, "PointerOffset"), a.get(item, kind, "bImplementedByK2")))
        rows[name] = entries, capacity
    return rows
