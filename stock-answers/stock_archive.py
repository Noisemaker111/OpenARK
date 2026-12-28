"""A read-only file presented to ARK serializers through the engine archive interface."""
import struct


def clear_allocations(a):
    """Serialized bitfields read their storage before writing the first bit."""
    before = {}
    for name, slot in (("GMalloc->Malloc", 1), ("FMemory::Malloc", 0)):
        before[name] = a.handlers[name]
        a.handlers[name] = lambda a, slot=slot: a.alloc(max(a.arg(slot), 1), note="memory ARK allocated")
    return before


class Archive:
    """An archive of ARK's that reads a file: `Serialize` gives the next bytes, and a link to an object is its number there."""

    def __init__(self, a):
        self.a, self.data, self.at, self.start, self.end = a, b"", 0, 0, 0
        a.archive = self
        table = a.alloc(0x180, note="the archive's functions", zero=False, keep=True)
        for at in range(0, 0x180, 8):
            a.write(table + at, struct.pack("<Q", a._slot(f"FArchive+{at:#x}")))
        a.handlers["FArchive+0x20"] = self.link
        a.handlers["FArchive+0x30"] = self.next
        # `CountBytes`: only an archive that measures memory does anything with it.
        a.handlers["FArchive+0x58"] = lambda a: None
        a.handlers["FArchive+0x70"] = lambda a: self.at
        self.obj = a.alloc(a.layouts.size("FArchive"), "FArchive", keep=True)
        a.write(self.obj, struct.pack("<Q", table))
        a.set(self.obj, "FArchive", "ArIsLoading", 1)
        a.set(self.obj, "FArchive", "ArIsPersistent", 1)

    def open(self, package, at, end):
        self.data, self.at, self.start, self.end = package.data, at, at, end
        self.a.set(self.obj, "FArchive", "ArUE4Ver", package.version)
        self.a.set(self.obj, "FArchive", "ArLicenseeUE4Ver", package.licensee)

    def begin(self):
        self.at = self.start

    def take(self, size):
        from ark_image import Unanswered
        if not 0 <= size <= self.end - self.at:
            raise Unanswered(f"ARK reads {size} bytes where {self.end - self.at} are left")
        self.at += size
        return self.data[self.at - size:self.at]

    def next(self, a):
        size = a.arg(2)
        size -= (size >> 63) << 64
        if size:
            a.write(a.arg(1), self.take(size))

    def link(self, a):
        a.write(a.arg(1), struct.pack("<q", struct.unpack("<i", self.take(4))[0]))
        return self.obj
