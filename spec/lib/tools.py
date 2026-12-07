"""Verify pinned tools before every launch and compile adapters from source."""
import hashlib
import os
from pathlib import Path
import subprocess

PINS = {
    "tla2tools": ("1.7.4", "936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88"),
    "community": ("202303072243", "c11d8435576681f48e98774a4ebf36090071516ed559cf194edb1671d4aa04e0"),
}
ROOT = Path(__file__).resolve().parent


def sha256(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify(tla, community):
    for name, path in (("tla2tools", tla), ("community", community)):
        if sha256(path) != PINS[name][1]:
            raise ValueError(f"{name} jar does not match pinned {PINS[name][0]}")


def compile_adapter(tla, community, output, javac="javac"):
    verify(tla, community)
    output = Path(output)
    output.mkdir(parents=True, exist_ok=True)
    sources = sorted((ROOT / "java").rglob("*.java"))
    subprocess.run(
        [str(javac), "-cp", os.pathsep.join(map(str, (tla, community))),
         "-d", str(output), *map(str, sources)],
        check=True, timeout=30,
    )
    return os.pathsep.join(map(str, (output, tla, community)))
