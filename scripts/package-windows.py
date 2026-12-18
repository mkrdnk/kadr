#!/usr/bin/env python3
"""Package a native x64 MSVC build of Kadr and verify the Windows smoke run."""

import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import tomllib
import zipfile


TARGET = "x86_64-pc-windows-msvc"
ROOT = Path(__file__).resolve().parent.parent


def check_executable(binary):
    with binary.open("rb") as stream:
        header = stream.read(64)
        if len(header) != 64 or header[:2] != b"MZ":
            raise ValueError(f"{binary} is not a Windows executable")
        stream.seek(struct.unpack_from("<I", header, 60)[0])
        if stream.read(6) != b"PE\0\0\x64\x86":
            raise ValueError(f"{binary} is not an x64 Windows executable")


def smoke(binary, profile):
    config = profile / "config"
    config.mkdir(parents=True)
    (config / "usage-policy").write_bytes(b"2\n")
    result = subprocess.run(
        [str(binary), "--smoke-ui"],
        env={**os.environ, "KADR_PROFILE_DIR": str(profile)},
        capture_output=True,
        timeout=30,
    )
    sys.stderr.write(result.stderr.decode("utf-8", errors="replace"))
    if result.returncode or any(
        marker not in result.stderr.splitlines()
        for marker in (b"kadr-ui-smoke: frame", b"kadr-ui-smoke: backend-ready")
    ):
        raise ValueError(f"Windows smoke failed (exit code {result.returncode})")
    state = (
        profile / "cache" / "torrents-v1" / "index.json",
        profile / "data" / "downloads.lock",
    )
    if not all(path.is_file() for path in state):
        raise ValueError("Windows smoke did not initialize the cache and download queue")


def package(binary, output, run_smoke):
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))[
        "workspace"
    ]["package"]["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:[+-][0-9A-Za-z.+-]+)?", version):
        raise ValueError("Invalid Cargo workspace version")

    check_executable(binary)
    output.mkdir(parents=True, exist_ok=True)
    name = f"kadr-{version}-windows-x86_64"
    with tempfile.TemporaryDirectory(prefix="kadr-win-", dir=output.parent) as tmp:
        work = Path(tmp)
        stage = work / name
        stage.mkdir()
        shutil.copyfile(binary, stage / "kadr.exe")
        subprocess.run(
            [
                sys.executable, str(ROOT / "scripts" / "package-licenses.py"),
                "--binary", str(binary), "--target", TARGET,
                "--output", str(stage / "licenses"), "--strict",
            ],
            cwd=ROOT, check=True,
        )
        shutil.copyfile(ROOT / "packaging" / "windows-readme.txt", stage / "README.txt")
        archive = work / f"{name}.zip"
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as zipped:
            for path in sorted(stage.rglob("*")):
                if path.is_file():
                    zipped.write(path, path.relative_to(work).as_posix())
        if run_smoke:
            extracted = work / "smoke"
            with zipfile.ZipFile(archive) as zipped:
                zipped.extractall(extracted)
            smoke(extracted / name / "kadr.exe", extracted / "profile")
        with archive.open("rb") as stream:
            checksum = hashlib.file_digest(stream, "sha256").hexdigest()
        archive.replace(output / archive.name)
        (output / f"{archive.name}.sha256").write_text(
            f"{checksum}  {archive.name}\n", encoding="ascii", newline="\n"
        )
    print(output / archive.name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target" / TARGET / "release" / "kadr-app.exe")
    parser.add_argument("--output", type=Path, default=ROOT / "target" / "dist")
    parser.add_argument("--smoke", action="store_true", help="run the packaged app on Windows")
    args = parser.parse_args()
    if args.smoke and sys.platform != "win32":
        parser.error("--smoke requires Windows")
    try:
        package(args.binary.resolve(), args.output.resolve(), args.smoke)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.exit(1, f"Windows packaging failed: {error}\n")


if __name__ == "__main__":
    main()
