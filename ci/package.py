"""Build a server ZIP from the release executable and reviewed game data."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile
import zipfile

import smoke


DOCUMENTS = (
    "README.md", "LICENSE.md", "LICENSE-SUMMARY.md", "CLA.md", "CONTRIBUTING.md",
    "THIRD_PARTY_NOTICES.md", "notices/dependencies.txt", "notices/native.txt",
    "notices/rust-stdlib.html", "notices/game-files.sha256",
)


def check_tag(tag):
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--no-deps"]
    ))
    versions = {"v" + p["version"] for p in metadata["packages"]}
    if versions != {tag} or not re.fullmatch(r"v\d+\.\d+\.\d+(-[A-Za-z0-9.-]+)?", tag):
        raise ValueError(f"Release tag {tag!r} must match the workspace version {versions}")


def game_files():
    inventory = Path("notices/game-files.sha256").read_text(encoding="utf-8")
    expected = {}
    for line in inventory.splitlines():
        digest, name = line.split("  ", 1)
        if name in expected or not re.fullmatch("[0-9a-f]{64}", digest):
            raise ValueError(f"Invalid inventory entry for {name}")
        expected[name] = digest
    actual = {p.as_posix() for p in Path("assets").rglob("*") if p.is_file()}
    if not expected or actual != expected.keys():
        raise ValueError(f"Asset inventory mismatch: {sorted(actual ^ expected.keys())[:5]}")
    return expected


def package(binary, output):
    expected = game_files()
    for name in DOCUMENTS:
        expected[name] = hashlib.sha256(Path(name).read_bytes()).hexdigest()
    data = binary.read_bytes()
    lower = data.lower()
    for marker in ("/home/", "/users/", "\\users\\"):
        if marker.encode() in lower or marker.encode("utf-16le") in lower:
            raise ValueError(f"Found a user directory in {binary}")
    expected[binary.name] = hashlib.sha256(data).hexdigest()
    output.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(output, "w", zipfile.ZIP_DEFLATED, compresslevel=5) as archive:
        for name in expected:
            source = binary if name == binary.name else Path(name)
            if source.is_symlink():
                raise ValueError(f"Unexpected symlink: {source}")
            archive.write(source, name)

    # Test the archive users will download, with no fallback to the source assets.
    with tempfile.TemporaryDirectory(prefix="necrod-package-") as folder:
        root = Path(folder)
        with zipfile.ZipFile(output) as archive:
            if archive.namelist() != list(expected):
                raise ValueError("Unexpected ZIP contents")
            mode = archive.getinfo(binary.name).external_attr >> 16
            if os.name != "nt" and not mode & stat.S_IXUSR:
                raise ValueError("Missing executable bit in Linux ZIP")
            archive.extractall(root)
        for name, digest in expected.items():
            if hashlib.sha256((root / name).read_bytes()).hexdigest() != digest:
                raise ValueError(f"Digest mismatch: {name}")
        if os.name != "nt":
            (root / binary.name).chmod(0o755)
        smoke.check(root, root / "assets")
    print(f"Verified {len(expected)} files in {output}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check-tag", action="store_true")
    if parser.parse_args().check_tag:
        check_tag(os.environ["GITHUB_REF_NAME"])
    else:
        system, exe = ("windows", "necrod.exe") if os.name == "nt" else ("linux", "necrod")
        package(Path("target/release") / exe, Path(f"target/dist/necrod-{system}-x86_64.zip"))
