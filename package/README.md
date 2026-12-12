# Desktop staging and file recovery

Use Bash and Python 3 on the development Mac. Keep the build and staging directories on APFS.

- `bash package/stage.sh --require-firmware` builds the usual Core and stages `$NVD_BUILD/pkgroot`.
- `bash package/stage.sh --early-firmware` builds the separate early Core with static verification and stages `$NVD_BUILD/early/pkgroot`. The staged binary must contain the two symbols from `NVDEarlyFirmware.s` and exactly one copy of the resource matching a pinned hash in `docs/FIRMWARE.md` §2.
- `--no-build` reuses existing artifacts. Both paths seal and verify staged bundles before publishing the manifest. `PKGROOT` overrides the output directory. Previous output is kept in a sibling `.previous.*` directory.

For a read-only preview, pass `--dry-run --volume-root "$fixture"` to either script, plus `--pkgroot "$pkg"` for installation. The scripts inspect only the named project components. They cannot establish driver exclusivity, SIP status, kernel collection admission or WindowServer readiness.

**Automatic AuxKC updates are disabled.** File changes require root and explicit `--skip-kmutil`. The legacy `--force` bypasses no checks. Writing NVDAccel2 requires target build 25G342. File changes alone can leave an older kernel collection active. A boot test requires separate approval, a verified collection and a recovery route.

Each file change first saves the affected items under a unique `private/var/backups/nvdriver-macos-*` on the target. `snapshot.json` lists file hashes, directories and previously absent items. Originals remain under `replaced/` after successful replacement. A caught failure attempts to undo all replacements. After an interruption, preserve the printed backup. Use `uninstall.sh --restore "$backup"` with the same volume to restore its verified `before/` contents, including removing newly added items. Restore creates a separate backup of the current files. Keep backups private. Restoration requires Python 3 and does not recover AuxKC.

## Offline verification on 25G342

- `python3 -B package/test_deploy.py -v` passed eight fixture tests including interrupted replacement, restore, uninstall, target version and dry-run scope. Ownership changes were mocked.
- `bash package/test_stage.sh` passed using existing builds of both Core variants, 18 SHA-256 entries and five signatures per package. Four invalid early inputs were rejected without replacing the prior package.
- No live installation, kernel collection operation or GPU test was performed.
