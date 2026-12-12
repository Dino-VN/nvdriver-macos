// SPDX-License-Identifier: MIT
// Optional local build only. The build script validates the complete ELF
// against docs/FIRMWARE.md before assembling from the APFS firmware directory.
.section __TEXT,__const
.p2align 4
.private_extern _nvd_early_firmware
_nvd_early_firmware:
.incbin "gsp_tu10x.bin"
Lfirmware_end:
.p2align 2
.private_extern _nvd_early_firmware_size
_nvd_early_firmware_size:
.long Lfirmware_end - _nvd_early_firmware
