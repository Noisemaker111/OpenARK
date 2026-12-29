"""MSF 7 / CodeView procedure types for private PDB names with no public C++ signature."""
from array import array
from functools import lru_cache
from mmap import ACCESS_READ, mmap
from struct import unpack_from

import ark_image as image
from ark_image import Unanswered

# CodeView's built-in types use the high byte for the pointer mode.
BASIC = {
    0x03: "void", 0x10: "signed char", 0x20: "unsigned char", 0x70: "char", 0x71: "wchar_t",
    0x11: "short", 0x21: "unsigned short", 0x72: "short", 0x73: "unsigned short",
    0x12: "long", 0x22: "unsigned long", 0x74: "int", 0x75: "unsigned int",
    0x13: "__int64", 0x23: "unsigned __int64", 0x76: "__int64", 0x77: "unsigned __int64",
    0x30: "bool", 0x40: "float", 0x41: "double",
}


BASIC_SIZE = {
    0x10: 1, 0x20: 1, 0x70: 1, 0x30: 1,
    0x11: 2, 0x21: 2, 0x71: 2, 0x72: 2, 0x73: 2,
    0x12: 4, 0x22: 4, 0x74: 4, 0x75: 4, 0x40: 4,
    0x13: 8, 0x23: 8, 0x76: 8, 0x77: 8, 0x41: 8,
}


def _numeric_leaf(data, at):
    """Read a CodeView numeric leaf at `at`, returning `(value, next_offset)`."""
    val, = unpack_from("<H", data, at)
    if val < 0x8000:
        return val, at + 2
    fmts = {0x8000: "<b", 0x8001: "<h", 0x8002: "<H", 0x8003: "<i", 0x8004: "<I", 0x8009: "<q", 0x800a: "<Q"}
    fmt = fmts.get(val)
    if not fmt:
        raise Unanswered("unknown CodeView numeric leaf")
    import struct
    return unpack_from(fmt, data, at + 2)[0], at + 2 + struct.calcsize(fmt)


def streams(data):
    if not data[:32].startswith(b"Microsoft C/C++ MSF 7.00"):
        raise Unanswered("not an MSF 7 symbol file")
    block, _, _, size, _, directory = unpack_from("<6I", data, 32)

    def pages(n):
        return (n+block-1)//block if n != 0xffffffff else 0

    def read(table, at, length):
        ids = unpack_from(f"<{pages(length)}I", table, at)
        return b"".join(data[i*block:(i+1)*block] for i in ids)[:length]

    root = read(data, directory*block, size)
    count, = unpack_from("<I", root)
    lengths = unpack_from(f"<{count}I", root, 4)
    starts = [4+4*count]
    for length in lengths:
        starts.append(starts[-1]+4*pages(length))
    return lambda i: read(root, starts[i], lengths[i])


def modules(stream):
    """The symbol records of each compiland, after its four-byte signature."""
    dbi = stream(3)
    end = 64 + unpack_from("<I", dbi, 24)[0]
    pos = 64
    while pos < end:
        index, length = unpack_from("<HI", dbi, pos+34)
        # Fixed module header, module name, object name, four-byte alignment.
        pos = (dbi.index(0, dbi.index(0, pos+64)+1)+4) & ~3
        if index == 0xffff or length <= 4:
            continue
        yield stream(index), 4, length


def symbols(chunks):
    for data, at, length in chunks:
        while at < length:
            size, kind = unpack_from("<HH", data, at)
            after = at+2+size
            if size < 2 or after > length:
                raise Unanswered("invalid CodeView symbol size")
            yield data, at, after, kind
            at = after


def procedures(stream, sections):
    """DBI module records point to private S_LPROC32 and S_GPROC32 symbols."""
    for data, at, after, kind in symbols(modules(stream)):
        if kind in (0x110f, 0x1110):
            tid, offset, section = unpack_from("<IIH", data, at+28)
            if 1 <= section <= len(sections):
                name = data[at+39:after].split(b"\0", 1)[0].decode(errors="replace")
                yield sections[section-1][1]+offset, name.replace(" ", "_"), tid


def decode(data, slots=False, types=False):
    """Index TPI once. Resolve only the records actually used by a procedure."""
    _, at, low, high, length = unpack_from("<5I", data)
    end = at+length
    offsets = array("I", [0])*low
    while at < end:
        offsets.append(at)
        at += 2 + unpack_from("<H", data, at)[0]
    if len(offsets) != high or at != end:
        raise Unanswered("inconsistent PDB type directory")

    def record(tid):
        if not low <= tid < high:
            raise Unanswered(f"unknown CodeView type {tid:#x}")
        at = offsets[tid]
        return at, unpack_from("<H", data, at+2)[0]

    @lru_cache(maxsize=65536)
    def size_of(tid):
        if tid < low:
            if tid >> 8 == 6:
                return 8
            if tid >> 8 == 0 and (tid & 255) in BASIC_SIZE:
                return BASIC_SIZE[tid & 255]
            return 0
        at, leaf = record(tid)
        if leaf == 0x1001:  # LF_MODIFIER
            return size_of(unpack_from("<I", data, at + 4)[0])
        if leaf == 0x1002:  # LF_POINTER
            _, attributes = unpack_from("<II", data, at + 4)
            mode = (attributes >> 5) & 7
            if mode in (0, 1, 4) and attributes & 31 == 12:
                return 8
            return (attributes >> 13) & 63
        if leaf == 0x1503:  # LF_ARRAY
            val, _ = _numeric_leaf(data, at + 12)
            return val
        if leaf in (0x1504, 0x1505, 0x1506):  # class, structure, union
            prop, = unpack_from("<H", data, at + 6)
            if prop & 0x80:  # forward reference
                return 0
            val, _ = _numeric_leaf(data, at + (12 if leaf == 0x1506 else 20))
            return val
        if leaf == 0x1507:  # LF_ENUM
            return size_of(unpack_from("<I", data, at + 8)[0])
        return 0

    @lru_cache(maxsize=65536)
    def spelling(tid):
        if tid < low:
            if tid == 0:
                raise Unanswered("variadic procedure")
            if tid & 255 not in BASIC or tid >> 8 not in (0, 6):
                raise Unanswered(f"unsupported CodeView primitive {tid:#x}")
            return BASIC[tid & 255] + (" *" if tid >> 8 else "")
        at, leaf = record(tid)
        if leaf == 0x1001:  # LF_MODIFIER
            return spelling(unpack_from("<I", data, at+4)[0])
        if leaf == 0x1002:  # LF_POINTER
            base, attributes = unpack_from("<II", data, at+4)
            mode = (attributes >> 5) & 7
            if mode == 3 and attributes & 31 == 12 and record(base)[1] == 0x1009:
                # LF_POINTER with a member-function representation. The
                # single-inheritance form is a code address. The multiple-
                # inheritance form adds a this adjustment and travels by
                # reference under the Windows x64 ABI.
                cls, rep = unpack_from("<IH", data, at+12)
                width = (attributes >> 13) & 63
                member, result, params, owner, _ = procedure(base)
                if not member or owner != spelling(cls) or (width, rep) not in ((8, 5), (16, 6)):
                    raise Unanswered("unsupported member-function pointer layout")
                return result + " (" + owner + "::*)(" + ",".join(params) + ")" + (" *" if width == 8 else " &")
            if mode not in (0, 1, 4) or attributes & 31 != 12:
                raise Unanswered("non-x64 pointer or pointer to member")
            if base >= low and record(base)[1] == 0x1008:  # pointer to LF_PROCEDURE
                _, result, params, _, _ = procedure(base)
                return result + " (" + ",".join(params) + ")" + (" *" if not mode else " &")
            return spelling(base) + (" *" if not mode else " &")
        if leaf == 0x1503:  # LF_ARRAY
            elem, _ = unpack_from("<II", data, at + 4)
            byte_size, _ = _numeric_leaf(data, at + 12)
            esize = size_of(elem)
            if esize <= 0 or byte_size <= 0 or byte_size % esize != 0:
                raise Unanswered("unsupported CodeView array size")
            return f"{spelling(elem)}[{byte_size // esize}]"
        if leaf in (0x1504, 0x1505, 0x1506, 0x1507):  # class, structure, union, enum
            start = at + (16 if leaf == 0x1507 else 12 if leaf == 0x1506 else 20)
            if leaf != 0x1507:
                size, = unpack_from("<H", data, start)
                start += 2
                if size >= 0x8000:
                    skip = {0x8002: 2, 0x8004: 4, 0x800a: 8}.get(size)
                    if not skip:
                        raise Unanswered("unknown CodeView object size")
                    start += skip
            name = data[start:data.index(0, start)].decode(errors="replace")
            return ("enum " if leaf == 0x1507 else "") + name
        raise Unanswered(f"unsupported CodeView type record {leaf:#x}")

    def procedure(tid):
        at, leaf = record(tid)
        if leaf == 0x1009:  # LF_MFUNCTION
            result, cls, this, cc, flags, count, args = unpack_from("<IIIBBHI", data, at+4)
            owner = spelling(cls) if this else ""
        elif leaf == 0x1008:  # LF_PROCEDURE
            result, cc, flags, count, args = unpack_from("<IBBHI", data, at+4)
            owner = ""
        else:
            raise Unanswered(f"unknown CodeView procedure {leaf:#x}")
        if cc != 0:
            raise Unanswered(f"unsupported CodeView calling convention {cc}")
        arg_at, kind = record(args)
        if kind != 0x1201 or unpack_from("<I", data, arg_at+4)[0] != count:
            raise Unanswered("variadic or incomplete argument list")
        params = tuple(spelling(i) for i in unpack_from(f"<{count}I", data, arg_at+8))
        return bool(owner), spelling(result), params, owner, bool(flags & 2)
    if types:
        return spelling
    return slot_table(data, offsets, record, procedure) if slots else procedure


def data_symbols(ark):
    """Typed variables at their actual addresses. A local static can be absent from the public name index."""
    def chunks(stream):
        # DBI SymRecordStream holds the file globals. Function statics live in the module streams.
        index, = unpack_from("<H", stream(3), 20)
        if index != 0xffff:
            records = stream(index)
            yield records, 0, len(records)
        yield from modules(stream)

    with image.PROGRAM.with_suffix(".pdb").open("rb") as f, mmap(f.fileno(), 0, access=ACCESS_READ) as data:
        stream = streams(data)
        spelling = decode(stream(2), types=True)
        out = {}
        for raw, at, after, kind in symbols(chunks(stream)):
            if kind not in (0x110c, 0x110d):  # S_LDATA32, S_GDATA32
                continue
            tid, off, section = unpack_from("<IIH", raw, at+4)
            if not 1 <= section <= len(ark.sections):
                continue
            label, start, size, *_ = ark.sections[section-1]
            if label != ".data" or off >= size:
                continue
            name = raw[at+14:after].split(b"\0", 1)[0].decode(errors="replace")
            try:
                entry = (name, spelling(tid)) if name else None
            except Unanswered:
                entry = None
            # Retain even unreadable or conflicting starts as boundaries.
            if out.setdefault(start+off, entry) != entry:
                out[start+off] = None
        return out


def signatures(ark):
    """Names may be overloaded and addresses may be folded. Require both to agree."""
    with image.PROGRAM.with_suffix(".pdb").open("rb") as f, mmap(f.fileno(), 0, access=ACCESS_READ) as data:
        stream = streams(data)
        procedure = decode(stream(2))
        out, types = {}, {}
        for r, name, tid in procedures(stream, ark.sections):
            if tid not in types:
                try:
                    types[tid] = procedure(tid)
                except Unanswered as error:
                    types[tid] = str(error)
            if out.setdefault((r, name), types[tid]) != types[tid]:
                out[r, name] = "ambiguous CodeView procedure"
        return out


def virtual_slots():
    """Map the introducing declaration of each virtual slot to its CodeView method signature."""
    with image.PROGRAM.with_suffix(".pdb").open("rb") as f, mmap(f.fileno(), 0, access=ACCESS_READ) as data:
        return decode(streams(data)(2), slots=True)


def slot_table(data, offsets, record, procedure):
    def after_number(at):
        leaf, = unpack_from("<H", data, at)
        if leaf < 0x8000:
            return at+2
        sizes = {0x8000: 1, 0x8001: 2, 0x8002: 2, 0x8003: 4, 0x8004: 4, 0x8009: 8, 0x800a: 8}
        if leaf not in sizes:
            raise Unanswered("unknown CodeView field offset")
        return at+2+sizes[leaf]

    def method(at, step):
        attrs, = unpack_from("<H", data, at)
        tid, = unpack_from("<I", data, at+step)
        at += step + 4
        if (attrs >> 2) & 7 in (4, 6):  # intro or pureintro, followed by the byte offset
            slot, = unpack_from("<I", data, at)
            return at+4, (slot, tid)
        return at, None

    def fields(pos, end):
        while pos+8 <= end:
            kind, = unpack_from("<H", data, pos)
            if kind in (0x1400, 0x151a):  # base class
                pos = after_number(pos+8)
            elif kind in (0x1404, 0x1409):  # continuation index or vftable
                pos += 8
            elif kind in (0x150d, 0x150e, 0x1510):  # member, static member or nested type
                at = after_number(pos+8) if kind == 0x150d else pos+8
                pos = data.index(0, at, end)+1
            elif kind in (0x1511, 0x150f):  # one method or an overload list
                if kind == 0x1511:
                    at, entry = method(pos+2, 2)
                    entries = [entry]
                else:
                    count, tid = unpack_from("<HI", data, pos+2)
                    q, leaf = record(tid)
                    if leaf != 0x1206:
                        return
                    limit = q+2+unpack_from("<H", data, q)[0]
                    q += 4
                    entries = []
                    for _ in range(count):
                        q, entry = method(q, 4)
                        if q > limit:
                            return
                        entries.append(entry)
                    at = pos+8
                pos = data.index(0, at, end)+1
                for entry in entries:
                    if entry:
                        yield data[at:pos-1].decode(errors="replace"), *entry
            else:
                return
            pos = (pos+3) & ~3

    table = {}
    for start in offsets:
        if not start:
            continue
        length, kind = unpack_from("<HH", data, start)
        if kind != 0x1203:
            continue
        for name, slot, tid in fields(start+4, start+2+length):
            try:
                sig = procedure(tid)
            except Unanswered:
                continue
            if sig[0]:
                table.setdefault((sig[3], slot), set()).add((name, sig))
    return table
