#!/usr/bin/env python3
"""Stage and relocate libmpv and the dependency closure from a native build."""
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys


def output(*args, env=None):
    return subprocess.check_output(args, text=True, env=env)


def macos(prefix, destination):
    pending = [prefix / "libmpv.2.dylib"]
    seen = set()
    system = ("/usr/lib/", "/System/Library/")
    while pending:
        source = pending.pop()
        if source.name in seen:
            continue
        seen.add(source.name)
        if not source.is_file():
            raise SystemExit(f"Unresolved macOS media dependency: {source}")
        result = destination / source.name
        shutil.copyfile(source, result)
        subprocess.run(["lipo", result, "-verify_arch", "arm64"], check=True)
        versions = re.findall(r"^\s*minos\s+(\d+(?:\.\d+)*)", output("xcrun", "vtool", "-show-build", result), re.M)
        if not versions or any(tuple(map(int, version.split("."))) > (13, 0, 0) for version in versions):
            raise SystemExit(f"{result.name} requires macOS newer than 13.0 or has no deployment target")
        install_id = output("otool", "-D", source).splitlines()[1].strip()
        dependencies = output("otool", "-L", source).splitlines()[1:]
        subprocess.run(["install_name_tool", "-id", f"@loader_path/{result.name}", result], check=True)
        for line in dependencies:
            dependency = line.strip().rsplit(" (", 1)[0]
            if dependency == install_id or dependency.startswith(system):
                continue
            name = Path(dependency).name
            staged_source = prefix / name
            if not staged_source.is_file():
                raise SystemExit(f"{result.name} uses a library outside the media build: {dependency}")
            pending.append(staged_source)
            subprocess.run(["install_name_tool", "-change", dependency, f"@loader_path/{name}", result], check=True)
        # CI loads the relocated libraries before they are signed for the DMG.
        subprocess.run(["codesign", "--force", "--sign", "-", result], check=True)


def linux(prefix, destination, notices):
    root = prefix / "libmpv.so.2"
    system = re.compile(r"^(ld-linux.*|lib(c|m|pthread|dl|rt|resolv|util|nss_[\w]+)\.so\..*|libvulkan\.so\..*)$")
    env = {**os.environ, "LD_LIBRARY_PATH": str(prefix)}
    dependencies = output("ldd", root, env=env)
    if "not found" in dependencies:
        raise SystemExit(dependencies)
    paths = [root]
    paths.extend(Path(path) for path in re.findall(r"=> (/\S+)", dependencies))
    inventory = []
    for path in paths:
        if system.fullmatch(path.name):
            continue
        staged = destination / path.name
        shutil.copyfile(path, staged)
        # The AppImage launcher prefers host graphics libraries globally.
        # The private media closure still needs its own codec versions first.
        subprocess.run(["patchelf", "--force-rpath", "--set-rpath", "$ORIGIN", staged], check=True)
        if path.parent == prefix:
            continue
        # The release runs on Debian/Ubuntu. Collect notices for each
        # distro-provided dependency that is actually copied.
        names = {str(path), str(path.resolve())}
        names.update(name.removeprefix("/usr") for name in tuple(names) if name.startswith("/usr/lib/"))
        names.update("/usr" + name for name in tuple(names) if name.startswith("/lib/"))
        for name in sorted(names):
            owner = subprocess.run(["dpkg-query", "-S", name], capture_output=True, text=True)
            if owner.returncode == 0:
                package = owner.stdout.split(": ", 1)[0].split(", ", 1)[0]
                break
        else:
            raise SystemExit(f"Cannot identify the license package for {path.name}")
        source = Path("/usr/share/doc") / package.split(":")[0] / "copyright"
        shutil.copyfile(source, notices / (package.replace(":", "_") + ".copyright"))
        for reference in set(re.findall(r"/usr/share/common-licenses/([\w.+-]+)", source.read_text(errors="replace"))):
            name = reference.rstrip(".")
            common = notices / "common-licenses"
            common.mkdir(exist_ok=True)
            shutil.copyfile(Path("/usr/share/common-licenses") / name, common / name)
        version = output("dpkg-query", "-W", "-f=${Version}", package)
        inventory.append(f"{path.name}\t{package}\t{version}")
    (notices / "SYSTEM-LIBRARIES.tsv").write_text("\n".join(sorted(inventory)) + "\n")
    staged_dependencies = output("ldd", destination / root.name)
    if "not found" in staged_dependencies or str(prefix) in staged_dependencies:
        raise SystemExit(staged_dependencies)


if __name__ == "__main__":
    prefix, destination, notices = map(lambda value: Path(value).resolve(), sys.argv[1:])
    if sys.platform == "darwin":
        macos(prefix, destination)
    else:
        linux(prefix, destination, notices)
