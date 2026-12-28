"""Which separate server bodies the native questioner must compare for each listed call."""
from native_blood import Program, ROOT, image
from native_questions import server_targets


def main():
    program = Program(image.Ark())
    directory = ROOT / "ark-server-list"
    rows = []
    for line in (directory / "stock.tsv").read_text().splitlines():
        family, name, why = line.split("\t")
        if why or family not in ("client call", "server call"):
            continue
        required = list(server_targets(name, family, program.funcs))
        if name + "_Implementation" not in required:
            raise ValueError("missing implementation for " + name)
        rows.append(f"{name}\t{' '.join(required)}\n")
    if not rows:
        raise ValueError("no open calls in the server list")
    (directory / "call-parts.tsv").write_text("".join(rows))


if __name__ == "__main__":
    main()
