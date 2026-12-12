#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Offline fixtures. No system volumes, privileged commands, or driver access."""
import contextlib
import io
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import deploy as d


class FileTests(unittest.TestCase):
    def setUp(self):
        parent = Path.home() / "nvd-build/boot-test"
        parent.mkdir(parents=True, exist_ok=True)
        scratch = tempfile.TemporaryDirectory(dir=parent)
        self.addCleanup(scratch.cleanup)
        self.volume = Path(scratch.name) / "fixture with spaces"
        self.stage = Path(scratch.name) / "pkgroot"
        for rel in d.ITEMS:
            self.put(self.stage, rel, "new")
        self.put(self.volume, d.ACCEL2, "old")
        self.other = self.volume / "Library/Extensions/Other.kext/Contents/Info.plist"
        self.other.parent.mkdir(parents=True)
        self.other.write_text("fixture")
        self.old = d.snapshot(self.volume, d.ITEMS)
        self.new = d.snapshot(self.stage, d.ITEMS)
        self.manifest = self.stage / "SHA256SUMS"
        self.manifest.write_text("".join(
            f"{digest}  {name}\n" for files in self.new.values()
            for name, digest in files.items() if digest != "dir"))
        self.args = ["--volume-root", str(self.volume)]
        output = contextlib.redirect_stdout(io.StringIO())
        output.__enter__()
        self.addCleanup(output.__exit__, None, None, None)

    @staticmethod
    def put(root, rel, content):
        path = root / rel
        if path.suffix:
            path = path / "Contents/MacOS" / path.stem
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)

    def test_dry_run_never_scans_extensions(self):
        iterate = Path.iterdir

        def guarded(path):
            self.assertNotEqual(path, self.volume / "Library/Extensions")
            self.assertNotEqual(path, self.other.parents[1])
            return iterate(path)

        with patch.object(Path, "iterdir", guarded), patch.object(subprocess, "run") as run:
            for flags in ([], ["--force"]):
                d.main(["install", "--dry-run", "--pkgroot", str(self.stage)] + flags + self.args)
            d.main(["uninstall", "--dry-run"] + self.args)
            self.assertEqual(len(run.call_args_list), 10)
            for call in run.call_args_list:
                self.assertEqual(call.args[0][0], "/usr/bin/codesign")
        self.assertFalse((self.volume / d.BACKUPS).exists())
        self.assertEqual(d.snapshot(self.volume, d.ITEMS), self.old)

    def test_default_and_force_refuse_writes(self):
        for command in [["install"], ["install", "--force"], ["uninstall"]]:
            with self.assertRaisesRegex(ValueError, "AuxKC"):
                d.main(command + self.args)
        self.assertFalse((self.volume / d.BACKUPS).exists())

    def test_accel2_build_gate(self):
        version = self.volume / "System/Library/CoreServices/SystemVersion.plist"
        version.parent.mkdir(parents=True)
        version.write_bytes(d.plistlib.dumps({"ProductBuildVersion": "other"}))
        with self.assertRaisesRegex(ValueError, "25G342"):
            d.verify_target(self.volume, self.new)
        d.verify_target(self.volume, dict.fromkeys(d.ITEMS))
        version.write_bytes(d.plistlib.dumps({"ProductBuildVersion": "25G342"}))
        d.verify_target(self.volume, self.new)

    def test_install_restore_and_uninstall(self):
        # Exercise the same filesystem transaction with the fixture owner's UID.
        with patch.object(d.os, "chown") as owner:
            backup = d.apply(self.volume, self.stage, self.new, self.old, True)
            owner.assert_called()
        self.assertEqual(d.snapshot(self.volume, d.ITEMS), self.new)
        source, saved = d.read_backup(self.volume, backup)
        self.assertEqual(saved, self.old)
        self.assertIsNone(saved["Library/GPUBundles/NVDMetal.bundle"])
        redo = d.apply(self.volume, source, saved, self.new)
        self.assertEqual(d.snapshot(self.volume, d.ITEMS), self.old)
        self.assertEqual(d.read_backup(self.volume, redo)[1], self.new)
        removed = d.apply(self.volume, None, dict.fromkeys(d.ITEMS), self.old)
        self.assertFalse((self.volume / d.ACCEL2).exists())
        source, saved = d.read_backup(self.volume, removed)
        d.apply(self.volume, source, saved, dict.fromkeys(d.ITEMS))
        self.assertEqual(d.snapshot(self.volume, d.ITEMS), self.old)
        self.assertEqual(self.other.read_text(), "fixture")

    def test_mid_install_failure_restores_replaced_and_absent(self):
        rename = Path.rename

        def failing(path, dest):
            if dest == self.volume / d.ITEMS[-1]:
                raise OSError("fixture copy failure")
            return rename(path, dest)

        with patch.object(Path, "rename", failing), self.assertRaisesRegex(OSError, "fixture"):
            d.apply(self.volume, self.stage, self.new, self.old)
        self.assertEqual(d.snapshot(self.volume, d.ITEMS), self.old)
        self.assertEqual(self.other.read_text(), "fixture")

    def test_damage_or_unrecognized_backup_item_refused(self):
        backup = d.apply(self.volume, self.stage, self.new, self.old)
        self.put(backup / "before", d.ACCEL2, "damaged")
        with self.assertRaisesRegex(ValueError, "changed"):
            d.read_backup(self.volume, backup)
        (backup / "snapshot.json").write_text(json.dumps({"../unknown": None}))
        with self.assertRaisesRegex(ValueError, "item list"):
            d.read_backup(self.volume, backup)
        self.assertEqual(d.snapshot(self.volume, d.ITEMS), self.new)

    def test_manifest_omission_or_external_path_refused(self):
        contents = self.manifest.read_text()
        for bad in (contents.split("\n", 1)[1], "0" * 64 + "  ../outside\n"):
            self.manifest.write_text(bad)
            with self.assertRaisesRegex(ValueError, "SHA256SUMS"):
                d.package(self.stage)

    def test_link_refused_before_changes(self):
        (self.volume / "usr").symlink_to(self.stage / "usr")
        with self.assertRaisesRegex(ValueError, "symlink"):
            d.main(["uninstall", "--dry-run"] + self.args)
        self.assertEqual(d.snapshot(self.stage, d.ITEMS), self.new)


if __name__ == "__main__":
    unittest.main()
