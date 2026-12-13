#!/usr/bin/env python3
"""Set the Kadr release version without resolving Rust dependencies."""

import fcntl
import re
import shutil
import sys
import tomllib
import xml.etree.ElementTree as ET
from datetime import date
from pathlib import Path
from tempfile import TemporaryDirectory


ROOT = Path(__file__).resolve().parents[1]
MANIFEST = Path("Cargo.toml")
LOCKFILE = Path("Cargo.lock")
APPSTREAM = Path("packaging/dev.kadr.Kadr.metainfo.xml")
PLIST = Path("packaging/macos/Info.plist")
CHANGELOG = Path("CHANGELOG.md")

# Keep the prerelease suffix compatible with RPM's Version field.
NUMBER = r"(?:0|[1-9][0-9]*)"
PRERELEASE_ID = rf"(?:{NUMBER}|[0-9]*[A-Za-z][0-9A-Za-z]*)"
VERSION = re.compile(rf"({NUMBER}\.{NUMBER}\.{NUMBER})(?:-{PRERELEASE_ID}(?:\.{PRERELEASE_ID})*)?")
VERSION_LINE = re.compile(r'(?m)^(version[ \t]*=[ \t]*")[^"]+(?=")')
RELEASE_ENTRY = re.compile(r"(?ms)^    <release\s[^>]*?(?:/>|>.*?</release>)\n")


def update_lockfile(text, members, version):
    # Keep Cargo's formatting and registry entries intact, even with an empty Cargo cache.
    header, *blocks = re.split(r"(?m)(?=^\[\[package\]\]$)", text)
    packages = tomllib.loads(text)["package"]
    previous_versions = {}
    for index, (package, block) in enumerate(zip(packages, blocks, strict=True)):
        name = package["name"]
        if name in members and "source" not in package:
            previous_versions[name] = package["version"]
            blocks[index] = VERSION_LINE.sub(rf"\g<1>{version}", block, count=1)
    if members != previous_versions.keys():
        missing = ", ".join(sorted(members - previous_versions.keys()))
        raise ValueError(f"Workspace packages missing from Cargo.lock: {missing}")

    updated = header + "".join(blocks)
    for name, previous in previous_versions.items():
        updated = updated.replace(f'\n "{name} {previous}",', f'\n "{name} {version}",')
    return updated


def appstream_order(version):
    base, prerelease, suffix = version.replace("~", "-", 1).partition("-")
    # AppStream compares digit runs numerically and orders dots after letters.
    parts = tuple(
        (letters.replace(".", "{"), int(digits or "0"))
        for letters, digits in re.findall(r"([A-Za-z.]*)([0-9]*)", suffix)
        if letters or digits
    )
    return tuple(map(int, base.split("."))), not prerelease, parts


def update_appstream(text, version, release_date, release_type):
    header, marker, releases = text.partition("  <releases>\n")
    if not marker:
        raise ValueError(f"Missing releases element in {APPSTREAM}")

    end = releases.index("  </releases>")
    insert_at = end
    appstream_version = version.replace("-", "~", 1)
    order = appstream_order(appstream_version)
    for match in RELEASE_ENTRY.finditer(releases, 0, end):
        entry = ET.fromstring(match[0])
        entry_version = entry.attrib["version"]
        if entry_version.replace("~", "-", 1) == version:
            return text, entry.get("date", release_date)
        if insert_at == end and appstream_order(entry_version) < order:
            insert_at = match.start()

    entry = f'    <release version="{appstream_version}" date="{release_date}" type="{release_type}"/>\n'
    return header + marker + releases[:insert_at] + entry + releases[insert_at:], release_date


def write_changes(original, updated):
    changed = [path for path in updated if original[path] != updated[path]]
    if not changed:
        return
    with TemporaryDirectory(prefix=".set-version-", dir=ROOT) as directory:
        staging = Path(directory)
        for index, path in enumerate(changed):
            for kind, contents in (("new", updated[path]), ("old", original[path])):
                staged = staging / f"{kind}-{index}"
                staged.write_text(contents, encoding="utf-8")
                shutil.copymode(ROOT / path, staged)
        applied = 0
        try:
            for index, path in enumerate(changed):
                (staging / f"new-{index}").replace(ROOT / path)
                applied += 1
        except BaseException:
            for index, path in enumerate(changed[:applied]):
                (staging / f"old-{index}").replace(ROOT / path)
            raise


def set_version(version, base):
    files = (LOCKFILE, APPSTREAM, PLIST, CHANGELOG, MANIFEST)
    original = {path: (ROOT / path).read_text(encoding="utf-8") for path in files}
    updated = original.copy()
    workspace = tomllib.loads(original[MANIFEST])["workspace"]
    members = set()
    for pattern in workspace["members"]:
        for member in ROOT.glob(pattern):
            manifest = tomllib.loads((member / "Cargo.toml").read_text(encoding="utf-8"))
            if manifest["package"].get("version") == {"workspace": True}:
                members.add(manifest["package"]["name"])
    header, marker, package = original[MANIFEST].partition("[workspace.package]\n")
    if not marker or not VERSION_LINE.search(package):
        raise ValueError(f"Missing workspace version in {MANIFEST}")
    updated[MANIFEST] = header + marker + VERSION_LINE.sub(rf"\g<1>{version}", package, count=1)
    updated[LOCKFILE] = update_lockfile(original[LOCKFILE], members, version)

    heading = re.search(rf"(?m)^## {re.escape(version)} — (\d{{4}}-\d{{2}}-\d{{2}})$", original[CHANGELOG])
    release_date = heading[1] if heading else date.today().isoformat()
    release_type = "stable" if version == base else "development"
    updated[APPSTREAM], release_date = update_appstream(original[APPSTREAM], version, release_date, release_type)
    if not heading:
        title, separator, history = original[CHANGELOG].partition("\n\n")
        updated[CHANGELOG] = f"{title}{separator}## {version} — {release_date}\n\n{history}"

    updated[PLIST], count = re.subn(
        r"(<key>CFBundleShortVersionString</key>\s*<string>)[^<]+",
        rf"\g<1>{base}",
        original[PLIST],
    )
    if count != 1:
        raise ValueError(f"Expected one CFBundleShortVersionString in {PLIST}")
    write_changes(original, updated)


def main(version):
    match = VERSION.fullmatch(version)
    if not match or any(int(part) >= 2**64 for part in match[1].split(".")):
        raise ValueError("Usage: make set-version VERSION=1.2.3 or VERSION=1.2.3-beta01")
    target = ROOT / "target"
    target.mkdir(exist_ok=True)
    with (target / "set-version.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        set_version(version, match[1])
    print(f"Kadr version: {version}")


if __name__ == "__main__":
    try:
        main(sys.argv[1] if len(sys.argv) > 1 else "")
    except (OSError, ValueError, ET.ParseError) as error:
        sys.exit(f"set-version: {error}")
