"""How a behaviour tree goes on: which child each composite takes after one ends."""
import struct

from questions import family

SELECTOR = "UBTComposite_Selector::GetNextChildHandler"
SEQUENCE = "UBTComposite_Sequence::GetNextChildHandler"


@family("tree", SELECTOR, SEQUENCE)
def next_child(w, rows):
    """The child after `previous` ended as `result` (0 succeeded, 1 failed, 2 aborted), of `children`: -2 when the
    composite is over, and `previous` -1 before any has run."""
    a = w.ark
    for function in (SELECTOR, SEQUENCE):
        rows.head(function, ["children", "previous", "result"], ["next"])

    def one(function):
        kind = function.split("::")[0]
        node = a.alloc(a.layouts.size(kind))
        for children in range(1, 7):
            a.set(node, "UBTCompositeNode", "Children", struct.pack("<Qii", 0, children, children))
            for previous in range(-1, children):
                for result in (0, 1, 2):
                    said = a.call(function, node, 0, previous, result) & 0xFFFFFFFF
                    rows.add(function, kind, [children, previous, result], [float(said - (1 << 32) if said >> 31 else said)])

    rows.each([SELECTOR, SEQUENCE], one)
