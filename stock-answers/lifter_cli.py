"""Direct runner for the pure-Blood `stock-answers/native-lifter` binary."""
from dataclasses import dataclass
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

import ark_image as image
import native_codeview

ROOT = Path(__file__).resolve().parents[1]
LIFTER_DIR = ROOT / "stock-answers" / "native-lifter"
CACHE_BIN = Path.home() / ".cache" / "openark" / "native-lifter"
_SNAKE_1 = re.compile(r"([A-Z]+)([A-Z][a-z])")
_SNAKE_2 = re.compile(r"([a-z0-9])([A-Z])")
_NON_ALNUM = re.compile(r"[^a-zA-Z0-9]+")


@dataclass(frozen=True)
class InspectRow:
    name: str
    ok: bool
    reason: str
    this_class: str = ""
    ret_kind: str = ""
    param_count: int = 0
    write_count: int = 0
    reads: tuple[tuple[str, str], ...] = ()
    calls: tuple[str, ...] = ()


def snake(text: str) -> str:
    s = _NON_ALNUM.sub("_", text).strip("_")
    s = _SNAKE_1.sub(r"\1_\2", s)
    s = _SNAKE_2.sub(r"\1_\2", s)
    return s.lower()


def ensure_binary() -> Path:
    """Build and cache the pure-Blood `native-lifter` release binary when sources change."""
    env_bin = os.environ.get("OPENARK_NATIVE_LIFTER")
    if env_bin and Path(env_bin).is_file():
        return Path(env_bin)
    sources = list(LIFTER_DIR.glob("*.blood"))
    newest = max((p.stat().st_mtime for p in sources), default=0.0)
    if CACHE_BIN.is_file() and CACHE_BIN.stat().st_mtime >= newest:
        return CACHE_BIN
    CACHE_BIN.parent.mkdir(parents=True, exist_ok=True)
    tmp_bin = CACHE_BIN.with_suffix(".tmp")
    subprocess.run(
        ["blood", "build", "native_lifter.main", "--release", "-o", str(tmp_bin)],
        cwd=LIFTER_DIR,
        check=True,
    )
    tmp_bin.replace(CACHE_BIN)
    return CACHE_BIN


def ensure_inputs(program) -> tuple[Path, Path, Path]:
    """Return `(exe_path, types_path, syms_path)` for `native-lifter`, caching exports in `image.KEEP`."""
    image.KEEP.mkdir(parents=True, exist_ok=True)
    exe_path = image.PROGRAM
    types_path = image.KEEP / "server-types.txt"
    if not types_path.is_file():
        types_path = image.KEEP / "types"
        if not types_path.is_file():
            raw = getattr(program.a.layouts, "raw", None)
            if raw is None:
                raise FileNotFoundError(f"missing PDB type dump in {image.KEEP}")
            types_path.write_bytes(raw if isinstance(raw, (bytes, bytearray)) else raw.encode("utf-8"))
    syms_path = image.KEEP / "lifter-syms.tsv"
    have_slots = False
    if syms_path.is_file():
        with syms_path.open("rb") as f:
            f.seek(max(0, syms_path.stat().st_size - 2_000_000))
            have_slots = b"@slot\t" in f.read()
    if not syms_path.is_file() or not have_slots:
        lines = []
        for name, places in program.a.by_name.items():
            for rva, sz, _kind, mangled in places:
                lines.append(f"{name}\t0x{rva:x}\t0x{sz:x}\t{mangled or ''}\n")
        try:
            slots = native_codeview.virtual_slots()
        except Exception:
            slots = {}
        for (owner, slot), entries in slots.items():
            if len(entries) == 1:
                method, _sig = next(iter(entries))
                lines.append(f"@slot\t{owner}\t{slot}\t{method}\n")
        tmp_syms = syms_path.with_suffix(".tmp")
        tmp_syms.write_text("".join(lines), encoding="utf-8")
        tmp_syms.replace(syms_path)
    return exe_path, types_path, syms_path


def _resolve_target_rows(program, targets) -> list[str]:
    rows = []
    for item in targets:
        if isinstance(item, tuple):
            name, family = item[0], item[1]
        else:
            name, family = item, "server"
        base_name, _, variant = name.partition("#")
        places = program.a.by_name.get(base_name, [])
        func_places = [(rva, sz) for rva, sz, kind, _ in places if kind == "func" and sz > 0]
        if not func_places:
            continue
        idx = int(variant) - 1 if variant else 0
        if idx < 0 or idx >= len(func_places):
            continue
        rva, sz = func_places[idx]
        rows.append(f"{name}\t0x{rva:x}\t0x{sz:x}\t{family}\n")
    return rows


def inspect_functions(program, names) -> dict[str, InspectRow]:
    """Run `native-lifter inspect` on `names` and return per-function metadata."""
    exe_path, types_path, syms_path = ensure_inputs(program)
    binary = ensure_binary()
    target_rows = _resolve_target_rows(program, names)
    if not target_rows:
        return {}
    with tempfile.TemporaryDirectory(dir=image.KEEP) as tmp:
        targets_tsv = Path(tmp) / "targets.tsv"
        targets_tsv.write_text("".join(target_rows), encoding="utf-8")
        proc = subprocess.run(
            [str(binary), "inspect", str(exe_path), str(types_path), str(syms_path), str(targets_tsv)],
            capture_output=True,
            text=True,
            check=True,
        )
    out: dict[str, InspectRow] = {}
    for line in proc.stdout.splitlines():
        cols = line.split("\t")
        if not cols:
            continue
        if cols[0] == "OK" and len(cols) >= 8:
            name = cols[1]
            reads = tuple(
                tuple(item.split(":", 1))
                for item in cols[6].split(",")
                if ":" in item
            )
            calls = tuple(c for c in cols[7].split(",") if c)
            out[name] = InspectRow(
                name=name,
                ok=True,
                reason="",
                this_class=cols[2],
                ret_kind=cols[3],
                param_count=int(cols[4]),
                write_count=int(cols[5]),
                reads=reads,
                calls=calls,
            )
        elif cols[0] == "STOP" and len(cols) >= 3:
            out[cols[1]] = InspectRow(name=cols[1], ok=False, reason=cols[2])
    return out


def translate_functions(program, targets, out_dir: Path, cache_dir: Path | None = None) -> dict[str, int]:
    """Run `native-lifter translate` to emit a Blood package in `out_dir`."""
    exe_path, types_path, syms_path = ensure_inputs(program)
    binary = ensure_binary()
    out_dir.mkdir(parents=True, exist_ok=True)
    target_rows = _resolve_target_rows(program, targets)
    with tempfile.TemporaryDirectory(dir=image.KEEP) as tmp:
        targets_tsv = Path(tmp) / "targets.tsv"
        targets_tsv.write_text("".join(target_rows), encoding="utf-8")
        cmd = [str(binary), "translate", str(exe_path), str(types_path), str(syms_path), str(targets_tsv), str(out_dir)]
        if cache_dir is not None:
            cache_dir.mkdir(parents=True, exist_ok=True)
            cmd.append(str(cache_dir))
        proc = subprocess.run(cmd, capture_output=True, text=True, check=True)
    stats = {"ok": 0, "stop": 0, "cache_hits": 0, "files": 0}
    for line in proc.stdout.splitlines():
        if line.startswith("TRANSLATE\t"):
            for part in line.split("\t")[1:]:
                k, _, v = part.partition("=")
                if k in stats and v.isdigit():
                    stats[k] = int(v)
    return stats


def run_generated_package(out_dir: Path, attempts: list[tuple[str, str]]) -> list[str]:
    """Build and execute a translated Blood package on `(function_name, frame_input)` attempts."""
    if not attempts:
        return []
    fn_dir = ROOT / "blood-ark-server" / "functions"
    frame_dir = (ROOT / "blood-ark-frame").resolve()
    shutil.copy2(fn_dir / "frame.blood", out_dir / "frame.blood")
    shutil.copy2(fn_dir / "numbers.blood", out_dir / "numbers.blood")
    (out_dir / "package.blood").write_text(
        f'Package {{\n    name: "blood_ark_server_functions"\n    deps: [\n        Dep {{ name: "blood_ark_frame", source: .Path {{ path: "{frame_dir}" }} }}\n    ]\n}}\n',
        encoding="utf-8",
    )
    in_path = out_dir / "_attempts.tsv"
    in_path.write_text("".join(f"{name}\t{frame}\n" for name, frame in attempts), encoding="utf-8")
    runner = out_dir / "_runner.blood"
    runner.write_text(
        'namespace blood_ark_server_functions\n\n'
        'pub fn main() -> u8 needs { std.sys.Fs, std.sys.Stdio } {\n'
        f'    let text = std.sys.Fs.read_text("{in_path}") catch {{ _ => return 2u8 }}\n'
        '    let lines = text.lines()\n'
        '    let i = 0u64\n'
        '    while i < lines.len() {\n'
        '        let line = lines[i]\n'
        '        i += 1u64\n'
        '        if line.is_empty() { continue }\n'
        '        let cols = line.split("\\t")\n'
        '        if cols.len() < 2u64 { continue }\n'
        '        let res = run_with_parents(cols[0u64].clone(), cols[1u64].clone(), false, Map.new<str, str>()) ?? "MISSING"\n'
        '        let _ = std.sys.Stdio.write_out("${res}\\n") catch { _ => () }\n'
        '    }\n'
        '    0u8\n'
        '}\n',
        encoding="utf-8",
    )
    bin_path = out_dir / "_runner_bin"
    db_path = out_dir / "_blood_db"
    subprocess.run(
        ["blood", "--db", str(db_path), "build", "blood_ark_server_functions.main", "-o", str(bin_path)],
        cwd=out_dir,
        check=True,
    )
    proc = subprocess.run([str(bin_path)], capture_output=True, text=True, check=True)
    return proc.stdout.splitlines()
