#!/usr/bin/env python3
"""Prepare an AppImage directory before it is packed. Run it in the build image.

1. Remove the Wayland libraries. They must come from the system that runs the app:
   the build system's copies do not fit a newer graphics driver, and the web view
   then aborts with EGL_BAD_PARAMETER and shows an empty window (Ubuntu 26.04).
2. Add the copyright file of every bundled library. Their licences require the
   notices to travel with them. It fails when a bundled binary has no owning
   Debian package or that package has no copyright file.
3. Put appimage-start-check.sh in front of the GTK start hook, so that a too old
   system gets a message and not silence. It fails when the hook is not there.

Usage: appimage-before-pack.py <AppDir> [--root <system root, for tests>]
       appimage-before-pack.py <AppDir extracted from a finished AppImage> --check
"""
import argparse
import os
import pathlib
import re
import shutil
import sys

# Not from a Debian package: our own program and the AppImage start files.
NOT_FROM_A_PACKAGE = {"usr/bin/shellx-drive-desktop", "AppRun", "AppRun.wrapped", "AppRun.linuxdeploy"}


def installed_files(root):
    """File name -> [(installed path, package)] from the dpkg file lists."""
    index = {}
    for listing in sorted((root / "var/lib/dpkg/info").glob("*.list")):
        package = listing.name[: -len(".list")].split(":")[0]
        for line in listing.read_text(encoding="utf-8", errors="surrogateescape").splitlines():
            index.setdefault(os.path.basename(line), []).append((line, package))
    return index


def owner(relative, index):
    candidates = index.get(os.path.basename(relative), [])
    # The same path as in the AppImage first, then the system library folders.
    for matches in (
        lambda path: path.endswith("/" + relative),
        lambda path: "/x86_64-linux-gnu/" in path,
        lambda path: True,
    ):
        for path, package in candidates:
            if matches(path):
                return package
    return None


def bundled_binaries(appdir):
    for path in sorted(appdir.rglob("*")):
        relative = path.relative_to(appdir).as_posix()
        if path.is_symlink() or not path.is_file() or relative in NOT_FROM_A_PACKAGE:
            continue
        with path.open("rb") as handle:
            if handle.read(4) == b"\x7fELF":
                yield relative


def copy_text(source, destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.is_symlink() or destination.exists():
        destination.unlink()
    # copyfile follows links, so a linked documentation folder gives a real file.
    shutil.copyfile(source, destination)


def add_start_check(appdir):
    hook = appdir / "apprun-hooks/linuxdeploy-plugin-gtk.sh"
    shebang, separator, rest = hook.read_text(encoding="utf-8").partition("\n")
    if not separator or not shebang.startswith("#!"):
        raise SystemExit("FAIL: the AppImage start hook has no shebang line")
    check = pathlib.Path(__file__).with_name("appimage-start-check.sh").read_text(encoding="utf-8")
    hook.write_text(f"{shebang}\n\n{check}{rest}", encoding="utf-8")


def check(appdir):
    """Refuse a finished AppImage that was packed without this step."""
    problems = [f"carries {path.name}" for path in sorted(appdir.glob("usr/lib/**/libwayland-*.so*"))]
    hook = appdir / "apprun-hooks/linuxdeploy-plugin-gtk.sh"
    if not hook.is_file() or "drive_minimum_glibc=" not in hook.read_text(encoding="utf-8"):
        problems.append("has no start check for a too old system")
    if not any(path.stat().st_size for path in appdir.glob("usr/share/doc/*/copyright")):
        problems.append("has no library copyright files")
    if problems:
        print("FAIL: the AppImage was not prepared by appimage-before-pack.py:", *problems, sep="\n  ", file=sys.stderr)
        return 1
    print("OK: the AppImage was prepared before packing")
    return 0


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("appdir", type=pathlib.Path)
    parser.add_argument("--root", type=pathlib.Path, default=pathlib.Path("/"))
    parser.add_argument("--check", action="store_true")
    arguments = parser.parse_args()
    appdir, root = arguments.appdir, arguments.root
    if arguments.check:
        return check(appdir)
    for library in appdir.glob("usr/lib/**/libwayland-*.so*"):
        library.unlink()
    add_start_check(appdir)
    index = installed_files(root)
    packages, missing, count = set(), [], 0
    for relative in bundled_binaries(appdir):
        count += 1
        package = owner(relative, index)
        if package and (root / "usr/share/doc" / package / "copyright").is_file():
            packages.add(package)
        else:
            missing.append(f"{relative} ({package or 'no package'})")
    common = set()
    for package in sorted(packages):
        relative = pathlib.Path("usr/share/doc") / package / "copyright"
        target = appdir / relative
        if target.parent.is_symlink():
            target.parent.unlink()
        copy_text(root / relative, target)
        # Debian copyright files point at these shared licence texts.
        text = target.read_text(encoding="utf-8", errors="replace")
        common.update(name.rstrip(".") for name in re.findall(r"/usr/share/common-licenses/([A-Za-z0-9.+-]+)", text))
    for name in sorted(common):
        relative = pathlib.Path("usr/share/common-licenses") / name
        source = root / relative
        if not source.is_file() and name.endswith(".0"):
            # Some packages write GPL-2.0 for the text Debian ships as GPL-2.
            source = source.with_name(name[:-2])
        if source.is_file():
            copy_text(source, appdir / relative)
        elif name:
            missing.append(f"{relative} (licence text named by a copyright file)")
    if missing or not count:
        print("FAIL: bundled files without a copyright file:", *(missing or ["no binaries found"]), sep="\n  ", file=sys.stderr)
        return 1
    print(f"OK: {count} bundled binaries, copyright files of {len(packages)} packages, {len(common)} shared licence texts")
    return 0


if __name__ == "__main__":
    sys.exit(main())
