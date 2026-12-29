"""Records real UDestructibleMesh::Serialize fracture-piece answers for all 1,613 DestructibleMesh
assets by running ShooterGame.exe's UDestructibleMesh::Serialize with NVIDIA PhysX 3.4 + APEX 1.3 DLLs.
"""
import math
import multiprocessing
import re
import struct
import sys
import time
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "stock-answers"))
sys.path.insert(0, str(ROOT / "client-answers"))

from ark_image import BASE, GoOn, Unanswered
import ask
from mesh_questions import Package, crc, flat, halved, listed, prepare, words
from skinned_questions import grown, name_there

APEX_DIR = Path.home() / ".cache/openark/apex/files/Engine/Binaries/ThirdParty/PhysX/PhysX-3.4/Win64/VS2013"
DM_DIR = Path("/var/tmp/dm-files")
DESTRUCTIBLE = "UDestructibleMesh::Serialize"
SAYS = halved(
    "chunks depths parents.all cdepths.all cflags.all parts.all hulls hulls.all "
    "bounds.all offsets.all uvs.all overlaps overlaps.all left"
)
WORKERS = 4


def fmt_va(a, fmt_addr, get_arg):
    fmt = a.text(fmt_addr).decode("latin-1", "replace")
    out, i, ai = [], 0, 0
    while i < len(fmt):
        if fmt[i] == "%" and i + 1 < len(fmt):
            if fmt[i + 1] == "%":
                out.append("%")
                i += 2
                continue
            m = re.match(r"%[-+ #0]*\d*(?:\.\d+)?(?:ll|l|I64|h|z)?([diuxXoscpfgGeE])", fmt[i:])
            if m:
                spec = m.group(1)
                v = get_arg(ai)
                ai += 1
                if spec == "s":
                    out.append(a.text(v).decode("latin-1", "replace") if v else "(null)")
                elif spec in ("d", "i"):
                    v &= 0xFFFFFFFF
                    if v >= 0x80000000:
                        v -= 0x100000000
                    out.append(str(v))
                elif spec == "u":
                    out.append(str(v & 0xFFFFFFFF))
                elif spec in ("x", "X", "p"):
                    out.append(format(v & 0xFFFFFFFFFFFFFFFF, "x" if spec != "X" else "X"))
                elif spec == "c":
                    out.append(chr(v & 0xFF))
                else:
                    out.append("0")
                i += len(m.group(0))
                continue
        out.append(fmt[i])
        i += 1
    return "".join(out).encode("latin-1", "replace")


def load_dll(a, name, place=APEX_DIR):
    raw = (place / f"{name}.dll").read_bytes()
    word = lambda form, at, data=raw: struct.unpack_from("<" + form, data, at)
    pe = word("I", 0x3C)[0]
    opt = pe + 24
    a.libraries = getattr(a, "libraries", 0) + 1
    made_for, at = word("Q", opt + 24)[0], BASE + 0x10000000 * a.libraries
    image = bytearray((word("I", opt + 56)[0] + 0xFFF) & ~0xFFF)
    for k in range(word("H", pe + 6)[0]):
        size, rva, stored, off = word("4I", opt + word("H", pe + 20)[0] + 40 * k + 8)
        image[rva:rva + stored] = raw[off:off + stored]
    block, left = word("II", opt + 112 + 8 * 5)
    while left > 0:
        page, size = word("II", block, image)
        for k in range((size - 8) // 2):
            entry = word("H", block + 8 + 2 * k, image)[0]
            if entry >> 12 == 10:
                where = page + (entry & 0xFFF)
                struct.pack_into("<Q", image, where, word("Q", where, image)[0] - made_for + at)
        block, left = block + size, left - size
    a._imports(image, raw, opt)
    a.uc.mem_map(at, len(image))
    a.uc.mem_write(at, bytes(image))
    text = lambda rva: bytes(image[rva:image.index(0, rva)]).decode()
    table = word("I", opt + 112)[0]
    count, functions, names, places = word("4I", table + 24, image)
    exports = {}
    for k in range(count):
        label = text(word("I", names + 4 * k, image)[0])
        exports[label] = at + word("I", functions + 4 * word("H", places + 2 * k, image)[0], image)[0]
        a.handlers[f"{name}!{label}"] = lambda a, to=exports[label]: GoOn(to)
    return at, exports


def boot_apex(a):
    bases, dlls, by_base = {}, {}, {}
    for name in ("PxFoundation_x64", "PhysX3Common_x64", "PhysX3_x64", "PhysX3Cooking_x64",
                 "ApexFramework_x64", "APEX_Destructible_x64", "APEX_Legacy_x64"):
        b, ex = load_dll(a, name)
        bases[name.lower()] = b
        dlls[name.lower()] = ex
        by_base[b] = ex

    def load_lib_a(a):
        s = a.text(a.arg(0)).decode("latin-1", "replace").replace("\\", "/").rsplit("/", 1)[-1].lower().removesuffix(".dll")
        return bases.get(s, 0)

    def load_lib_w(a):
        s = a.wide(a.arg(0)).replace("\\", "/").rsplit("/", 1)[-1].lower().removesuffix(".dll")
        return bases.get(s, 0)

    def get_proc(a):
        return by_base.get(a.arg(0), {}).get(a.text(a.arg(1)).decode("latin-1", "replace"), 0)

    def fpclass(a):
        x = a.darg(0)
        if math.isnan(x): return 0x002
        if math.isinf(x): return 0x200 if x > 0 else 0x004
        if x == 0.0: return 0x020 if math.copysign(1.0, x) < 0 else 0x040
        return 0x100 if x > 0 else 0x008

    for k, v in [
        ("KERNEL32!LoadLibraryA", load_lib_a), ("KERNEL32!LoadLibraryW", load_lib_w),
        ("KERNEL32!LoadLibraryExA", load_lib_a), ("KERNEL32!LoadLibraryExW", load_lib_w),
        ("KERNEL32!GetModuleHandleA", load_lib_a), ("KERNEL32!GetModuleHandleW", load_lib_w),
        ("KERNEL32!GetProcAddress", get_proc), ("KERNEL32!FreeLibrary", lambda a: 1),
        ("KERNEL32!EncodePointer", lambda a: a.arg(0)), ("KERNEL32!DecodePointer", lambda a: a.arg(0)),
        ("KERNEL32!VerSetConditionMask", lambda a: 0), ("KERNEL32!VerifyVersionInfoW", lambda a: 1),
        ("KERNEL32!VerifyVersionInfoA", lambda a: 1), ("KERNEL32!GetLogicalProcessorInformation", lambda a: 0),
        ("KERNEL32!GetSystemInfo", lambda a: a.write(a.arg(0), bytes(48)) or None),
        ("KERNEL32!InitializeCriticalSection", lambda a: None), ("KERNEL32!InitializeCriticalSectionAndSpinCount", lambda a: 1),
        ("KERNEL32!EnterCriticalSection", lambda a: None), ("KERNEL32!LeaveCriticalSection", lambda a: None),
        ("KERNEL32!DeleteCriticalSection", lambda a: None), ("KERNEL32!TlsAlloc", lambda a: 1),
        ("KERNEL32!TlsFree", lambda a: 1), ("KERNEL32!TlsGetValue", lambda a: 0), ("KERNEL32!TlsSetValue", lambda a: 1),
        ("KERNEL32!GetCurrentProcessId", lambda a: 1000), ("KERNEL32!GetCurrentThreadId", lambda a: 1),
        ("KERNEL32!GetTickCount", lambda a: 1000), ("KERNEL32!GetTickCount64", lambda a: 1000),
        ("KERNEL32!OutputDebugStringA", lambda a: None), ("KERNEL32!Sleep", lambda a: None),
        ("KERNEL32!SwitchToThread", lambda a: 0), ("KERNEL32!CreateEventA", lambda a: 1),
        ("KERNEL32!CreateEventW", lambda a: 1), ("KERNEL32!CloseHandle", lambda a: 1),
        ("KERNEL32!SetEvent", lambda a: 1), ("KERNEL32!ResetEvent", lambda a: 1),
        ("KERNEL32!WaitForSingleObject", lambda a: 0), ("KERNEL32!CreateFileMappingA", lambda a: 0),
        ("KERNEL32!MapViewOfFile", lambda a: 0), ("KERNEL32!UnmapViewOfFile", lambda a: 1),
        ("KERNEL32!GetEnvironmentVariableA", lambda a: 0), ("KERNEL32!GetLastError", lambda a: 0),
        ("KERNEL32!QueryPerformanceFrequency", lambda a: (a.write(a.arg(0), struct.pack("<Q", 10_000_000)), 1)[1]),
        ("MSVCR120!_lock", lambda a: None), ("MSVCR120!_unlock", lambda a: None),
        ("MSVCR120!__dllonexit", lambda a: a.arg(0)), ("MSVCR120!_fpclass", fpclass),
        ("MSVCR120!_isnan", lambda a: int(math.isnan(a.darg(0)))), ("MSVCR120!_finite", lambda a: int(math.isfinite(a.darg(0)))),
        ("MSVCR120!malloc", lambda a: a.alloc(max(a.arg(0), 1), zero=True)),
        ("MSVCR120!calloc", lambda a: a.alloc(max(a.arg(0) * a.arg(1), 1), zero=True)),
        ("MSVCR120!free", lambda a: None),
        ("MSVCR120!??2@YAPEAX_K@Z", lambda a: a.alloc(max(a.arg(0), 1), zero=True)),
        ("MSVCR120!??3@YAXPEAX@Z", lambda a: None),
        ("MSVCR120!??_U@YAPEAX_K@Z", lambda a: a.alloc(max(a.arg(0), 1), zero=True)),
        ("MSVCR120!??_V@YAXPEAX@Z", lambda a: None),
        ("MSVCR120!strlen", lambda a: len(a.text(a.arg(0)))),
        ("MSVCR120!strcmp", lambda a: (a.text(a.arg(0)) > a.text(a.arg(1))) - (a.text(a.arg(0)) < a.text(a.arg(1)))),
        ("MSVCR120!strncmp", lambda a: (a.text(a.arg(0))[:a.arg(2)] > a.text(a.arg(1))[:a.arg(2)]) - (a.text(a.arg(0))[:a.arg(2)] < a.text(a.arg(1))[:a.arg(2)])),
        ("MSVCR120!_stricmp", lambda a: (a.text(a.arg(0)).lower() > a.text(a.arg(1)).lower()) - (a.text(a.arg(0)).lower() < a.text(a.arg(1)).lower())),
        ("MSVCR120!memcmp", lambda a: (a.read(a.arg(0), a.arg(2)) > a.read(a.arg(1), a.arg(2))) - (a.read(a.arg(0), a.arg(2)) < a.read(a.arg(1), a.arg(2)))),
        ("MSVCR120!strchr", lambda a: (p := a.text(a.arg(0)).find(bytes([a.arg(1) & 0xff]))) >= 0 and (a.arg(0) + p) or 0),
        ("MSVCR120!strcpy_s", lambda a: (a.write(a.arg(0), a.text(a.arg(2)) + b"\0"), 0)[1]),
        ("MSVCR120!strncpy_s", lambda a: (a.write(a.arg(0), a.text(a.arg(2))[:a.arg(3)] + b"\0"), 0)[1]),
    ]:
        a.handlers[k] = v
    def do_sprintf(a):
        s = fmt_va(a, a.arg(1), lambda k: a.arg(2 + k))
        a.write(a.arg(0), s + b"\0")
        return len(s)

    def do_snprintf(a):
        cap = a.arg(1)
        s = fmt_va(a, a.arg(2), lambda k: a.arg(3 + k))[:max(0, cap - 1)]
        if cap:
            a.write(a.arg(0), s + b"\0")
        return len(s)

    def do_snprintf_s(a):
        cap = a.arg(1)
        s = fmt_va(a, a.arg(3), lambda k: a.arg(4 + k))[:max(0, cap - 1)]
        if cap:
            a.write(a.arg(0), s + b"\0")
        return len(s)

    def do_vsprintf(a):
        va = a.arg(2)
        s = fmt_va(a, a.arg(1), lambda k: a.u64(va + 8 * k))
        a.write(a.arg(0), s + b"\0")
        return len(s)

    def do_vsnprintf(a):
        cap, va = a.arg(1), a.arg(3)
        s = fmt_va(a, a.arg(2), lambda k: a.u64(va + 8 * k))[:max(0, cap - 1)]
        if cap:
            a.write(a.arg(0), s + b"\0")
        return len(s)

    def do_vsnprintf_s(a):
        cap, va = a.arg(1), a.arg(4)
        s = fmt_va(a, a.arg(3), lambda k: a.u64(va + 8 * k))[:max(0, cap - 1)]
        if cap:
            a.write(a.arg(0), s + b"\0")
        return len(s)

    a.handlers["MSVCR120!sprintf"] = do_sprintf
    a.handlers["MSVCR120!_snprintf"] = do_snprintf
    a.handlers["MSVCR120!sprintf_s"] = do_snprintf
    a.handlers["MSVCR120!_snprintf_s"] = do_snprintf_s
    a.handlers["MSVCR120!vsprintf"] = do_vsprintf
    a.handlers["MSVCR120!_vsnprintf"] = do_vsnprintf
    a.handlers["MSVCR120!_vsnprintf_s"] = do_vsnprintf_s

    alloc = a.alloc(8); a.write(alloc, struct.pack("<Q", BASE + a.table_of("FPhysXAllocator")))
    err = a.alloc(8); a.write(err, struct.pack("<Q", BASE + a.table_of("FPhysXErrorCallback")))
    foundation = a.call(dlls["pxfoundation_x64"]["PxCreateFoundation"], 0x1000000, alloc, err)
    scale = a.alloc(16); a.write(scale, struct.pack("<fff", 1.0, 1000.0, 10.0))
    physics = a.call(dlls["physx3_x64"]["PxCreateBasePhysics"], 0x3040000, foundation, scale, 0, 0)
    cparams = a.alloc(64); a.write(cparams, struct.pack("<Ifff", 0, 1.0, 1000.0, 10.0))
    cooking = a.call(dlls["physx3cooking_x64"]["PxCreateCooking"], 0x3040000, foundation, cparams)
    desc = a.alloc(0x88)
    wire = a.alloc(32); a.write(wire, b"ApexWireframe\0")
    solid = a.alloc(32); a.write(solid, b"ApexSolidShaded\0")
    struct_bytes = bytearray(0x88)
    struct.pack_into("<Q", struct_bytes, 0x08, foundation)
    struct.pack_into("<I", struct_bytes, 0x10, 0x3040000)
    struct.pack_into("<Q", struct_bytes, 0x18, physics)
    struct.pack_into("<Q", struct_bytes, 0x20, cooking)
    struct.pack_into("<Q", struct_bytes, 0x30, BASE + a.rva("GApexNullRenderResourceManager"))
    struct.pack_into("<Q", struct_bytes, 0x38, BASE + a.rva("GApexResourceCallback"))
    struct.pack_into("<Q", struct_bytes, 0x48, wire)
    struct.pack_into("<Q", struct_bytes, 0x50, solid)
    struct_bytes[0x58] = 1
    struct.pack_into("<I", struct_bytes, 0x74, 0x80)
    a.write(desc, bytes(struct_bytes))
    errcode = a.alloc(8)
    apex = a.call(dlls["apexframework_x64"]["CreateApexSDK"], desc, errcode, 1)
    a.set_global("GApexSDK", struct.pack("<Q", apex))
    vtable = a.u64(apex)
    s_leg = a.alloc(32); a.write(s_leg, b"Legacy\0")
    s_des = a.alloc(32); a.write(s_des, b"Destructible\0")
    a.call(a.u64(vtable + 0x48), apex, s_leg, errcode)
    mod_des = a.call(a.u64(vtable + 0x48), apex, s_des, errcode)
    dv = a.u64(mod_des)
    a.call(a.u64(dv + 0x28), mod_des, a.call(a.u64(dv + 0x40), mod_des))
    a.set_global("GApexModuleDestructible", struct.pack("<Q", mod_des))
    a.set_global("GIsConsoleServer", b"\0")
    a.write(0x144C15A00, struct.pack("<I", 1))
    return bases["apex_destructible_x64"]


def file_of(pkg):
    rel = re.sub("^/Game/", "ShooterGame/Content/", re.sub("^/Engine/", "Engine/Content/", pkg)) + ".uasset"
    p = DM_DIR / rel
    if p.exists():
        return p
    lower = rel.lower()
    for f in DM_DIR.rglob("*.uasset"):
        if str(f.relative_to(DM_DIR)).lower() == lower:
            return f
    return None


def worker(chunk):
    chunk_id, packages = chunk
    a = ask.Ark()
    archive, construct = prepare(a)
    a.handlers["FArchive+0x28"] = name_there
    grown(a)
    dbase = boot_apex(a)
    asset_off = a.layouts.field("UDestructibleMesh", "ApexDestructibleAsset")[0]
    tmp = a.alloc(32)
    out = []
    t0 = time.monotonic()
    for pkg_name in packages:
        try:
            path = file_of(pkg_name)
            if path is None:
                out.append((pkg_name, None, "file not found"))
                continue
            pkg = Package(path.read_bytes())
            exp = next(e for e in pkg.exports if e[0] == "DestructibleMesh")
            mesh = construct(a, "UDestructibleMesh")
            archive.open(pkg, pkg.native(exp), exp[4] + exp[5])
            a.call(DESTRUCTIBLE, mesh, archive.obj)
            asset = a.u64(mesh + asset_off)
            if not asset:
                out.append((pkg_name, flat([0, 0, (0, 0), (0, 0), (0, 0), (0, 0), 0, (0, 0), (0, 0), (0, 0), (0, 0), 0, (0, 0), archive.end - archive.at]), ""))
            else:
                chunks = a.call(dbase + 0xbc270, asset) & 0xFFFFFFFF
                depths = a.call(dbase + 0xbc710, asset) & 0xFFFFFFFF
                parents = struct.pack(f"<{chunks}I", *(a.call(dbase + 0xbc370, asset, i) & 0xFFFFFFFF for i in range(chunks)))
                cdepths = struct.pack(f"<{chunks}H", *(a.call(dbase + 0xbc280, asset, i) & 0xFFFF for i in range(chunks)))
                cflags = struct.pack(f"<{chunks}I", *(a.call(dbase + 0xbc310, asset, i) & 0xFFFFFFFF for i in range(chunks)))
                parts = [a.call(dbase + 0xbccb0, asset, i) & 0xFFFFFFFF for i in range(chunks)]
                hulls_list = [a.call(dbase + 0xbcc10, asset, p) & 0xFFFFFFFF for p in parts]
                bounds, offsets, uvs = [], [], []
                for i in range(chunks):
                    a.call(dbase + 0xbc140, asset, tmp, i)
                    bounds.append(a.read(tmp, 24))
                    a.call(dbase + 0xbc3c0, asset, tmp, i)
                    offsets.append(a.read(tmp, 12))
                    a.call(dbase + 0xbc480, asset, tmp, i)
                    uvs.append(a.read(tmp, 8))
                ov_total, ov_bytes = 0, []
                for d in range(depths):
                    cnt = a.call(dbase + 0xbbfe0, asset, d) & 0xFFFFFFFF
                    ov_total += cnt
                    ov_bytes.append(words(cnt))
                    if cnt:
                        ptr = a.call(dbase + 0xbc040, asset, d)
                        ov_bytes.append(a.read(ptr, 8 * cnt))
                vals = flat([
                    chunks, depths,
                    crc(parents), crc(cdepths), crc(cflags),
                    crc(struct.pack(f"<{chunks}I", *parts)),
                    sum(hulls_list), crc(struct.pack(f"<{chunks}I", *hulls_list)),
                    crc(*bounds), crc(*offsets), crc(*uvs),
                    ov_total, crc(*ov_bytes),
                    archive.end - archive.at,
                ])
                out.append((pkg_name, vals, ""))
        except (Unanswered, Exception) as e:
            out.append((pkg_name, None, str(e).split(" < ")[0]))
    ok_cnt = sum(1 for _, v, _ in out if v is not None)
    print(f"[chunk {chunk_id:02d}] {ok_cnt}/{len(packages)} ok ({time.monotonic() - t0:.1f}s)", flush=True)
    return out


def main():
    from concurrent.futures import as_completed
    ckpt = Path("/var/tmp/dm-checkpoint.tsv")
    done = {}
    if ckpt.exists():
        for line in ckpt.read_text().splitlines():
            if not line:
                continue
            pkg, vals = line.split("\t", 1)
            done[pkg] = vals
    packages = listed("DestructibleMesh")
    todo = [p for p in packages if p not in done]
    chunk_size = 4
    chunks = [(i // chunk_size, todo[i:i + chunk_size]) for i in range(0, len(todo), chunk_size)]
    print(f"DestructibleMesh: {len(packages)} total, {len(done)} checkpointed, {len(todo)} remaining ({len(chunks)} chunks, {WORKERS} workers)", flush=True)
    t_start = time.monotonic()
    fails = []
    if chunks:
        with ProcessPoolExecutor(WORKERS, multiprocessing.get_context("fork")) as pool:
            futs = [pool.submit(worker, c) for c in chunks]
            for fut in as_completed(futs):
                batch = fut.result()
                with ckpt.open("a") as f:
                    for pkg, vals, why in batch:
                        if vals is not None:
                            s = " ".join(str(v) for v in vals)
                            done[pkg] = s
                            f.write(f"{pkg}\t{s}\n")
                        else:
                            fails.append((pkg, why))
    # Retry any single-mesh OOM failures individually with a fresh heap.
    if fails:
        print(f"Retrying {len(fails)} failed meshes individually...", flush=True)
        retry_fails = []
        with ProcessPoolExecutor(WORKERS, multiprocessing.get_context("fork")) as pool:
            for batch in pool.map(worker, [(9000 + i, [p]) for i, (p, _) in enumerate(fails)]):
                with ckpt.open("a") as f:
                    for pkg, vals, why in batch:
                        if vals is not None:
                            s = " ".join(str(v) for v in vals)
                            done[pkg] = s
                            f.write(f"{pkg}\t{s}\n")
                        else:
                            retry_fails.append((pkg, why))
        fails = retry_fails
    print(f"Done: {len(done)}/{len(packages)} succeeded, {len(fails)} failed", flush=True)
    if fails:
        from collections import Counter
        print("Failures:", Counter(w for _, w in fails).most_common(10), flush=True)
    out_path = ROOT / "client-answers/answers/destructible_meshes.tsv"
    lines = [f"# {DESTRUCTIBLE}\tcopy\t{' '.join(SAYS)}", f"% {DESTRUCTIBLE}\t1\t1"]
    for pkg in sorted(done):
        lines.append(f"{DESTRUCTIBLE}\t{pkg}\t0\t{done[pkg]}")
    for pkg in sorted(done):
        lines.append(f"%= {DESTRUCTIBLE}\t{pkg}\t{pkg}")
    out_path.write_text("\n".join(lines) + "\n")
    print(f"Wrote {out_path} ({out_path.stat().st_size / 1e3:.1f} KB)", flush=True)


if __name__ == "__main__":
    main()
