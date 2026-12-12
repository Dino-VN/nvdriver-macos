#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Manage only this project's files. Never scan other bundles or modify AuxKC."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import stat
import subprocess
import sys
import tempfile

ACCEL2 = "Library/Extensions/NVDAccel2.kext"
ITEMS = (
    "Library/Extensions/NVDCore.kext",
    "Library/Extensions/NVDFramebuffer.kext",
    "Library/Extensions/NVDAccel.kext",
    ACCEL2,
    "Library/GPUBundles/NVDMetal.bundle",
    "usr/local/bin/nvd-smi",
    "usr/local/bin/nvd-fwload",
)
BACKUPS = "private/var/backups"


def checked(root, rel):
    """Reject links even when the final item is absent."""
    path = root
    for part in Path(rel).parts:
        path /= part
        if path.is_symlink():
            raise ValueError(f"symlink refused: {path}")
    return path


def entries(path):
    mode = path.lstat().st_mode
    if not (stat.S_ISREG(mode) or stat.S_ISDIR(mode)):
        raise ValueError(f"expected file or directory: {path}")
    yield path
    if stat.S_ISDIR(mode):
        for child in path.iterdir():
            yield from entries(child)


def snapshot(root, items):
    """Record absent items explicitly. Traverse only the selected NVD paths."""
    result = {}
    for rel in items:
        path = checked(root, rel)
        if not path.exists():
            result[rel] = None
            continue
        if path.is_dir() != rel.endswith((".kext", ".bundle")):
            raise ValueError(f"unexpected item type: {path}")
        result[rel] = {
            str(p.relative_to(root)): hashlib.sha256(p.read_bytes()).hexdigest()
            if p.is_file() else "dir" for p in entries(path)
        }
    return result


def package(root):
    sums = checked(root, "SHA256SUMS")
    if not sums.is_file():
        raise ValueError(f"missing manifest: {sums}")
    items = snapshot(root, ITEMS)
    if items[ACCEL2] is None:
        del items[ACCEL2]
    for rel, files in items.items():
        path = root / rel
        if files is None:
            raise ValueError(f"missing staged item: {path}")
        if path.is_dir() and not (path / "Contents/MacOS" / path.stem).is_file():
            raise ValueError(f"missing executable: {path}")
    # Compare to our own file list. Never open a path supplied by the manifest.
    lines = sorted(f"{digest}  {name}" for files in items.values()
                   for name, digest in files.items() if digest != "dir")
    if sorted(sums.read_text().splitlines()) != lines:
        raise ValueError("SHA256SUMS mismatch or incomplete file list")
    for rel in items:
        if (root / rel).is_dir():
            subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict",
                            root / rel], check=True)
    print(f"Verified {len(lines)} SHA-256 entries and staged bundle signatures.")
    if not (root / ITEMS[0] / "Contents/Resources/gsp_tu10x.bin").is_file():
        print("WARNING: NVDCore has no GSP-RM firmware resource.")
    return items


def read_backup(volume, backup):
    parent = checked(volume, BACKUPS)
    if (backup.is_symlink() or backup.resolve().parent != parent
            or not backup.name.startswith("nvdriver-macos-")):
        raise ValueError(f"expected an NVD backup under {parent}")
    info = backup.stat()
    if info.st_uid != os.geteuid() or info.st_mode & 0o077:
        raise ValueError("expected a private backup owned by this account")
    source = checked(backup, "before")
    index = checked(backup, "snapshot.json")
    if not source.is_dir() or not index.is_file():
        raise ValueError("backup incomplete")
    saved = json.loads(index.read_text())
    if not isinstance(saved, dict) or not saved or not set(saved).issubset(ITEMS):
        raise ValueError("invalid backup item list")
    if snapshot(source, saved) != saved:
        raise ValueError("backup contents changed")
    return source, saved


def prepare(source, dest, expected, install=False):
    dest.mkdir()
    for rel, files in expected.items():
        if files is None:
            continue
        target = dest / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["/bin/cp", "-Rp", source / rel, target], check=True)
        if install:
            for path in entries(target):
                os.chown(path, 0, 0)
                path.chmod(0o755 if path.is_dir() or path == target
                           or path.parent.name == "MacOS" else 0o644)
    if snapshot(dest, expected) != expected:
        raise ValueError(f"copy verification failed: {dest}")


def verify_target(volume, desired):
    # IOAcceleratorFamily2 slots were measured only on 25G342.
    if desired.get(ACCEL2) is not None:
        version = checked(volume, "System/Library/CoreServices/SystemVersion.plist")
        if plistlib.loads(version.read_bytes()).get("ProductBuildVersion") != "25G342":
            raise ValueError("NVDAccel2 requires target build 25G342")


def apply(volume, source, desired, current, install=False):
    """Save a complete preimage before any target replacement, including removal."""
    parent = checked(volume, BACKUPS)
    parent.mkdir(parents=True, exist_ok=True)
    backup = Path(tempfile.mkdtemp(prefix="nvdriver-macos-", dir=parent))
    print(f"Backup: {backup}", flush=True)
    prepare(volume, backup / "before", current)
    (backup / "snapshot.json").write_text(json.dumps(current, indent=2) + "\n")
    pending = backup / "pending"
    prepare(source, pending, desired, install)
    if snapshot(volume, current) != current:
        raise ValueError("target changed during backup")
    moved, placed = [], []
    try:
        for rel in desired:
            target = checked(volume, rel)
            if current[rel] is not None:
                old = backup / "replaced" / rel
                old.parent.mkdir(parents=True, exist_ok=True)
                target.rename(old)
                moved.append((old, target))
            if desired[rel] is not None:
                target.parent.mkdir(parents=True, exist_ok=True)
                (pending / rel).rename(target)
                placed.append((target, pending / rel))
        if snapshot(volume, desired) != desired:
            raise ValueError("target verification failed")
    except BaseException:
        failures = []
        for src, dst in reversed(moved + placed):
            try:
                if dst.exists() or dst.is_symlink():
                    raise FileExistsError(dst)
                src.rename(dst)
            except OSError as error:
                failures.append(str(error))
        if failures or snapshot(volume, current) != current:
            raise RuntimeError(f"rollback incomplete, preserve {backup}: {failures}")
        print("Restored previous files after error.", file=sys.stderr)
        raise
    return backup


def main(argv):
    if not argv or argv[0] not in ("install", "uninstall"):
        raise ValueError("expected install or uninstall")
    install = argv[0] == "install"
    parser = argparse.ArgumentParser(prog=f"bash package/{argv[0]}.sh", allow_abbrev=False,
                                     description=__doc__)
    parser.add_argument("--dry-run", action="store_true", help="validate and preview without writes")
    parser.add_argument("--volume-root", type=Path, default=Path("/"))
    parser.add_argument("--skip-kmutil", action="store_true",
                        help="explicitly allow file changes only, leaving AuxKC untouched")
    if install:
        build = Path(os.getenv("NVD_BUILD", Path.home() / "nvd-build"))
        parser.add_argument("--pkgroot", type=Path, default=Path(os.getenv("PKGROOT", build / "pkgroot")))
        parser.add_argument("--force", action="store_true", help="legacy option, bypasses no checks")
    else:
        parser.add_argument("--restore", type=Path, help="restore the exact file set of an NVD backup")
    args = parser.parse_args(argv[1:])
    volume = args.volume_root.resolve(strict=True)
    if not volume.is_dir():
        raise ValueError("expected volume directory")
    if not args.dry_run:
        if not args.skip_kmutil:
            raise ValueError("automatic AuxKC updates disabled. Use --dry-run for a preview")
        if os.geteuid() != 0:
            raise ValueError("file changes require root")
    print("Other drivers are not inspected. Conflict status unknown. AuxKC unchanged.")
    if install:
        source = args.pkgroot.resolve(strict=True)
        if source == volume:
            raise ValueError("package and target must differ")
        desired = package(source)
    elif args.restore:
        source, desired = read_backup(volume, args.restore)
    else:
        source, desired = None, dict.fromkeys(ITEMS)

    if not args.dry_run:
        verify_target(volume, desired)
    current = snapshot(volume, desired)
    if args.dry_run:
        print(f"Would back up existing items and record absences under {volume / BACKUPS}.")
    for rel in desired:
        verb = "remove" if desired[rel] is None else "replace"
        if current[rel] is None:
            verb = "absent" if desired[rel] is None else "add"
        print(f"  {verb} {volume / rel}")
    if args.dry_run:
        print("DRY-RUN COMPLETE. No files modified.")
    elif source is None and all(value is None for value in current.values()):
        print("No NVD files present.")
    else:
        apply(volume, source, desired, current, install)
        print("File changes verified. AuxKC remains unchanged.")


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except (ValueError, OSError, RuntimeError, plistlib.InvalidFileException,
            subprocess.CalledProcessError) as error:
        sys.exit(f"error: {error}")
