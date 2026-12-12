# M4d Stage 2 scanout on TU106

For the pending EDID mode publication, mode-switch bounds and current offline
package verification, see [DISPLAY-MODES-VERIFICATION.md](DISPLAY-MODES-VERIFICATION.md).

At bring-up level 9, `nvddisp=1` runs `nv-display::Stage2` on the NVDCore
firmware worker before it publishes the live GSP session. The bridge uses
R580 `GSP_RM_ALLOC` (103), `GSP_RM_CONTROL` (76), and `FREE` (10) with a
private display client. It allocates device, subdevice, Display Common,
Display Root, SF User, Core, Window 0, and CursorImm objects.
[RM routing and ContextDMA](../reference/nvdriver/src/nvidia/kernel/gsp_route.rs)
· [Display object initialization](../reference/nvdriver/kernel-open/nvidia-modeset/nvidia_rs_modeset.c)

The bridge registers a 64 KiB block from the R580 host VRAM heap for
Display Instance Memory. BAR0 PRAMIN writes the ContextDMA descriptors and
hash entries. Two coherent XNU rings feed Core and Window 0. The first
frame uses one of two pitch-linear XRGB8888 buffers in coherent system
memory and shows eight vertical color bars. Completion waits for GET
and idle channel state, then observes a fresh `LAST_DATA` for the Window.
The GPU uses mapped DMA addresses and the kernel getter reports a CPU
physical address. Stage 2 uses BAR0 and coherent DMA.
[Display backend](../kernel/nv-xnu/src/display.rs)
· [TU102 display registers](https://github.com/NVIDIA/open-gpu-doc/blob/master/manuals/turing/tu102/dev_display_withoffset.ref.txt)

DisplayPort checks the existing transmitter configuration and the sink's
D0, lane lock and alignment before deciding whether to train. A usable
existing link goes directly to a Core modeset with the PHY left in place.
This can select a lower refresh rate than a fresh link. Fresh training uses
the sink's enhanced-framing capability and leaves flush mode on every
head before continuing. Mode selection uses the final link bandwidth.
HDMI uses RGB8 TMDS limits from CTA EDID
and sets the HDMI sink caps for SCDC when advertised. Selection prefers
1080p240, then preferred 1080p, then the highest usable 1080p refresh, then
other advertised progressive modes. The CTA decoder recognizes the
common 1080p and 720p video codes as well as detailed timings.
[Timing selection](../kernel/nv-display/src/modeset.rs)
· [EDID decoding](../kernel/nv-display/src/edid.rs)

`NVDCore::getDisplayScanout` snapshots the active surface's CPU physical
address, dimensions, stride, refresh in millihertz, and optional raw EDID.
`NVDDisplay` in IORegistry publishes the mode and EDID after presentation
completes. Display errors log the failing operation and keep the GSP
session available. DMA stays wired through teardown and is quarantined
if display client release or GSP teardown fails. Stage 1's fixed GOP
aperture needs an IOKit remap path before a live handoff. IOFramebuffer
page flips and VBL dispatch are pending.
[NVDCore integration](../kernel/kext/NVDCore/NVDCore.cpp)

## Coordinator hardware check

Boot the updated kext with `nvddisp=1 nvdbringup=0`. The explicit level 0
leaves the worker ready for a firmware upload. Use the staged R580 image:

```sh
sudo "$HOME/nvd-build/nvd-fwload" --level 9 "$HOME/nvd-build/firmware/gsp_tu10x.bin"
ioreg -r -n NVDCore -l
```

Look for `Stage 2 display ready` in NVDCore's log, the `NVDDisplay` property,
the color bars, and the monitor's reported signal and refresh. Check DP
and HDMI separately, including a 1080p60 sink. After a display failure,
check that live GSP telemetry still responds. TU106 scanout, link lock,
and failure recovery on hardware are unverified.

## Tahoe 26.7.3 hardware observation (2026-12-09)

`kmutil showloaded --list-only` reported NVDCore UUID `09A5AD8A-…` on
build `25G342`. `sysctl -n kern.bootargs` showed `nvdbringup=0 nvddisp=1`.
At 16:24:47, after `StageFirmware`, `log show` for the `/NVDCore` sender
recorded `TU106 GSP ready`, successful DisplayPort AUX and SOR flush
commands, then `DP_CTRL` (`0x00731343`) returning `0xffff` with error
bits `0x80000000` at HBR2, HBR and RBR (four lanes each). Stage 2 stopped
before scanout. The 16:48 boot showed PCI detection alone.

Both firmware delivery paths schedule the same `bootFirmware` worker.
`log show` for `kernelmanagerd` recorded the boot resource request being
rejected by the restricted lookup table at 15:06.

A one-shot `launchd` job staged the firmware at 17:10:39, 596 ms after
NVDCore logged PCI detection. The same SOR flush and four-lane DP_CTRL
sequence failed with the same statuses as the manual run. The flush-exit
RPC succeeded, but Stage 2 returned before submitting Core or Window
scanout and has no GOP restoration step on this error path. WindowServer
continued logging after the Stage 2 failure, and the next boot only probed
PCI. Verified with `/var/log/nvd-fwload-once.log` and `log show --predicate`
filtered by the NVDCore sender and WindowServer process.

The [R580.178.04 DP control header](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/ctrl/ctrl0073/ctrl0073dp.h#L573-L581)
defines `0x80000000` as a link-training error. The invalid-parameter,
disconnected, clock-recovery and channel-equalization bits were clear, so
the underlying training failure and the precise transition that removed the
old signal remain unverified.

The previous code enabled flush on the SOR and requested exit for head 0
only. The [R580.178.04 SOR control header](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/ctrl/ctrl5070/ctrl5070or.h#L501-L560)
specifies that the SOR remains flushed until the last head exits. The
driver now uses `HEAD_ALL` on exit.

At 17:27:38, UUID `C4B7D363-…` reported a transmitter link at HBR2 ×1
via `DP_GET_LINK_CONFIG`. The following DPCD reads passed the driver
checks for D0, matching rate and lane count, and lane lock and alignment.
`DP_CTRL` with `SKIP_HW_PROGRAMMING` (`cmd=0x283`, `data=0x41401`)
returned `0xffff` with `err=0x80000000`. Full retraining returned the
same error. All-head flush exit succeeded. `nvd-smi` reported live GSP
telemetry (52 °C, 229/6144 MiB VRAM) while the monitor had no signal.
Verified with `log show` filtered to the NVDCore sender and `nvd-smi`.

On this verified-link path the driver now proceeds to Core and Window
submission without `DP_CTRL` or SOR flush. The existing training path
handles absent or unlocked links. Scanout remains unverified on hardware.

At 17:34:34, UUID `03D2EA08-…` kept the HBR2 ×1 link and completed
`SET_MONITOR_POWER` (`0x730295`). Core completion after PUT returned
`0x40` (`NV_ERR_INVALID_STATE`) before the first Window submission.
IORegistry had no `NVDDisplay`, and `nvd-smi` still read GSP telemetry.
The monitor kept showing the frame visible at firmware load. The log
does not identify the rejected method or distinguish a channel exception
from another invalid-state result.

Core usage bounds now follow the [R580 NVC57D method header](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/class/clc57d.h#L346-L466).
The packet clears the undocumented format and usage bits, sets the
pixel-fetch limit to the unscaled width, and declares two output scaler
taps. A subsequent completion failure records GET, CHN_STATUS, and the
TU102 display front-end exception registers before returning the error.

At 17:42:20, UUID `F32041DF-…` reached `GET=PUT=0xa8` on Core, then
timed out with `CHN_STATUS=0xa00c0007`. The TU102 display register manual
decodes stage 1 as `WAIT_FOR_UPD`, and the exception reason and error code
were both zero. Stage 2 was still waiting on Core and had not submitted
Window. `log show` for the NVDCore sender confirmed the sequence, and
`nvd-smi` continued to read live GSP telemetry.

The driver now posts both updates before polling Core and Window and
requires a fresh scan event for presentation. This follows
[Core kickoff](../reference/nvdriver/kernel-open/nvidia-modeset/nvidia_rs_modeset.c#L3016)
and [Window kickoff](../reference/nvdriver/kernel-open/nvidia-modeset/nvidia_rs_modeset.c#L3101)
in the reference driver. The mock holds Core in `WAIT_FOR_UPD` until the
Window PUT. Hardware completion remains unverified. If Core still stalls,
the driver reads and logs supervisor state without acknowledging events.

At 17:49:33, UUID `26C8CE93-…` reported Core `PUT=0xa8`, `GET=0x30`,
`CHN_STATUS=0xa00c0008`, `EXCEPT=0x4801`, `ARG=0x41`, and `ERR=0x20`.
The TU102 exception register identifies `INVALID_ARG` and method word
`0x801` (byte offset `0x2004`). Supervisor state and control events were
zero. Verified with `log show` filtered by the NVDCore sender.

The [R580 NVC57D header](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/class/clc57d.h#L480-L538)
defines method `0x2004` as `HEAD_SET_CONTROL_OUTPUT_RESOURCE`. Argument
`0x41` selected Window 0 for extended packets in bits 31:26. Stage 2
uses that window for pixels, so the packet now selects `EXT_PACKET_WIN_NONE`
and emits `0xfc000041` for the measured mode. Hardware validation is pending.

At 17:56:01, UUID `973DDF41-…` consumed the full Core packet (`GET=PUT=0xa8`)
without an exception reason, confirming that `0x2004` was accepted. Core
returned to `WAIT_FOR_UPD` and timed out with no supervisor event pending.
The monitor still showed the previous frame. `log show` verified the
register values, and `nvd-smi` still read live telemetry.

The initial Core and Window updates now request a mutual interlock using
`SET_WINDOW_INTERLOCK_FLAGS` (Core) and `SET_INTERLOCK_FLAGS` (Window).
Later standalone Window flips explicitly clear the Core interlock.
The Window packet also sets two input scaler taps to match the Core usage
bounds. Core failures now log the Window registers as well. Hardware
completion remains unverified.
[Core method fields](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/class/clc57d.h#L185-L192)
· [Window method fields](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/class/clc57e.h#L285-L288)

## First frame and DisplayPort reconnect

The user observed a frozen frame after firmware upload and `No Signal`
after reconnecting the DisplayPort cable. The boot still had UUID
`973DDF41-…` loaded. `nvd-smi` reported live GSP telemetry and `ioreg`
found no `NVDDisplay`. The latest first-frame error remained the 17:56
Core timeout. The packaged interlock build `D4DF5562-…` is pending test.

The tested build could not recover after unplug. `NVDCore::prepareInterrupt`
leaves the interrupt source disabled, and `GspQueue::handle_background`
has no `EVENT_POST_EVENT` display dispatch.
[Interrupt setup](../kernel/kext/NVDCore/NVDCore.cpp#L407)
· [GSP event handling](../kernel/nv-xnu/src/gsp_queue.rs#L185)

For the next first-frame test, keep the cable connected. A Window
exception points to the failing Window method or DMA handle. If Core
and Window both reach PUT and remain pending, compare the boot-active
head (`SYSTEM_GET_ACTIVE`, flags zero) against Stage 2's fixed head 0,
and read the SOR owner and per-head ELV block on a subsequent diagnostic
run. These checks distinguish routing and timing from packet parsing.
[Active head query](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/ctrl/ctrl0073/ctrl0073system.h#L610-L655)
· [Turing display registers](https://github.com/NVIDIA/open-gpu-doc/blob/master/manuals/turing/tu102/dev_display_withoffset.ref.txt)

## Stage 2 hot-plug test

With `nvddisp=1`, NVDCore samples `SYSTEM_GET_CONNECT_STATE` on its live
display RM client every 500 ms. Two matching samples confirm a transition.
The worker accepts an initial no-monitor result and stays available after
a first-frame failure if the initial connector probe succeeded.

On disconnect it withdraws `NVDDisplay`. On reconnect it frees the display
RM client, waits for Core and Window DMA to deallocate, clears the old
instance-memory bindings and probes EDID again. It then uses the existing
training and first-frame path. An unconfirmed teardown leaves the previous
buffers pinned and reports a hot-plug failure. The GSP session stays live.

For a hardware check, run `nvd-fwload --level 9` with the monitor connected.
Unplug the cable for at least two seconds, then reconnect it. Look for
`Stage 2 display disconnected` followed by `Stage 2 display ready after
hot-plug` or `Stage 2 display hot-plug failed at …` in the NVDCore log.
Successful scanout displays color bars and republishes `NVDDisplay`.
Desktop remapping and physical hot-plug are pending validation.

On 2026-12-09 at 22:40:53, UUID `78370248-…` reached Core PUT/GET
`0xb0/0xb0` and Window 0 PUT/GET `0x68/0x68`. Core remained in
`WAIT_FOR_UPD` (`0xa00c0007`) until timeout. The Turing manual decodes
`SUPERVISOR_MAIN=0x10` as mode switch in progress. Raw display control
events were zero at the time of the snapshot. Window 0 had a pending
read and no exception reason, with raw `EXCEPTERR=0x1d`.

After cable reinsertion the user saw the same frozen frame return.
`log show` for the NVDCore sender contained neither a disconnect nor a
hot-plug restart, and `ioreg` still showed no `NVDDisplay`. Signal
reacquisition was observed. Driver-managed reconnect and first-frame
presentation were unverified in this run.

## Firmware head routing

Stage 2 now queries `SYSTEM_GET_ACTIVE` with flags zero before allocating
channels and keeps the reported active head for the selected connector.
`SPECIFIC_GET_VALID_HEAD_WINDOW_ASSIGNMENT` selects a compatible Window.
The same route drives SOR ownership, DMA channel instances, buffer bindings
and LAST_DATA completion. If RM reports no active route, head 0 is the
startup default. The offline test routes the boot display on head 2 through
Window 3. The Mac's actual boot route and first-frame completion are pending
hardware verification. A Core timeout now includes per-head supervisor and
ELV-block snapshots.
[Active head query](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/ctrl/ctrl0073/ctrl0073system.h#L610-L655)
· [Window assignment query](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/ctrl/ctrl0073/ctrl0073specific.h#L1981-L2005)

At 22:53:16, UUID `2113A65B-…` reported display `0x400` on firmware
head 0 and allowed Window 0. Both channels reached `GET=PUT`. The
Core timeout repeated with `SUPERVISOR_MAIN=0x10`, zero raw control
events, and zero head supervisor and ELV-block state. `ioreg` had no
`NVDDisplay`. The measured route therefore matches the previous build.

`nvd-smi` also returned `NV_ERR_INSUFFICIENT_RESOURCES (0x1a)`.
`GspQueue::push` returns this status when the command ring is full,
but the live failure did not identify its origin. A poll timeout can
leave its command queued. The hot-plug worker now stops on the first
failed connection query except for RM's explicit `NV_ERR_NOT_READY`.
The mock stalls GSP command consumption and verifies that polling
does not issue a second command, keeps scanout metadata, and leaves
telemetry usable once command consumption resumes. Modeset completion
remains unresolved.

## Offline verification

| Command | Result |
| --- | --- |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-display" cargo test --manifest-path kernel/nv-display/Cargo.toml` | 19 passed. Covers boot head 2 routed through Window 3, reuse of the locked HBR2 ×1 link, and retraining when it is unlocked. |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-xnu-host" cargo test --manifest-path kernel/nv-xnu/Cargo.toml` | 16 passed. Includes a stalled GSP queue, repeated DP reconnect, startup without a monitor, transient connection, and retaining DMA if the previous channels do not deallocate. |
| `bash tools/build-kext.sh --verify` | 429/429 kernel symbols resolved. Zero vector, MMX, or red-zone findings in NVDCore or its Rust archive. |
| `bash package/stage.sh --no-build --require-firmware` and `bash package/install.sh --dry-run` | Verified all 12 staged files. NVDCore UUID `3420E82E-9F21-33AC-A03D-822F7865EC7E`. |
| `bash tools/build-fb-kext.sh --verify` | 363/363 kernel symbols resolved. Zero vector, MMX, or red-zone findings in NVDFramebuffer. |
| `bash tools/verify-all.sh --quick` | Eight passed. The quick option skips the upstream core unit suite. |
| `"$HOME/nvd-build/nvd-fwload" --level 9 --dry-run "$HOME/nvd-build/firmware/gsp_tu10x.bin"` | Accepted the 30,483,544-byte image in 30 chunks. |

## Core update timeout diagnostics

`kmutil showloaded --list-only` and `log show` still identify the
`2113A65B-…` run above. The reference display driver assigns the SOR,
trains DP if needed, and posts Core and Window. Its sequence has no
separate host acknowledgement for the modeset supervisor. R580's public
kernel display ABI uses `SYSTEM_MAP_SHARED_DATA` for per-head vblank
counters. The bandwidth callback for `DISPLAY_MODESET` dispatches on
Tegra, so it does not supply a missing TU106 supervisor step.
[Reference commit sequence](../reference/nvdriver/kernel-open/nvidia-modeset/nvidia_rs_modeset.c#L2884)
· [R580 display HAL dispatch](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/nvidia/generated/g_kern_disp_nvoc.c#L456)
· [R580 display shared-memory ABI](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/nvidia/generated/g_kern_disp_nvoc.h#L71)

The diagnostic build samples raw display events during the existing Core
completion wait. Its timeout log records the OR of the samples and the
RM interrupt status, mask, and enable. It also records the raster
counter before Core PUT and at failure, the raster generator status,
and any GSP Xid reported through the receive queue. These additional
reads do not acknowledge interrupts or change the submitted methods.
[TU102 display registers](https://github.com/NVIDIA/open-gpu-doc/blob/master/manuals/turing/tu102/dev_display_withoffset.ref.txt)
· [Core completion and timeout log](../kernel/nv-xnu/src/display.rs#L495)
· [R580 GSP event decoding](../reference/nvdriver/src/nvidia/kernel/ga10x_gsp.rs#L2233)

`RG_DPCA` holds the frame counter in bits 31:16 and the scanline in
bits 15:0. A changing frame counter establishes that the raster advanced
during the wait. A static counter with `RG_STATUS.STALLED` set points to
the raster or timing path. Supervisor bits 2:0 pending in raw status and
absent from RM status identify where to compare interrupt masks and
enable. A zero sampled mask can miss events between polls. Hardware
measurements from this build and a fix for the stall remain pending.

| Command | Result |
| --- | --- |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-xnu-host" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-xnu/Cargo.toml` | 16 passed. |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-display" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-display/Cargo.toml` | 19 passed. |
| `bash tools/build-kext.sh --verify` | 429/429 kernel symbols resolved. Zero vector, MMX, or red-zone findings. |
| `PKGROOT="$HOME/nvd-build/pkgroot-wait-for-upd" bash package/stage.sh --no-build --require-firmware` | 12 files verified. |
| `bash package/install.sh --dry-run --pkgroot "$HOME/nvd-build/pkgroot-wait-for-upd" --volume-root "$nvd_diag_volume"` | Passed with an empty temporary target directory. |
| `xcrun dwarfdump --uuid "$HOME/nvd-build/pkgroot-wait-for-upd/Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore"` | `AF97D617-1E0A-3ED5-BFFA-220ECFA82CB8` (x86_64). |

## Rejected cursor and first Window update

At 23:19:04 on 2026-12-09, `kmutil showloaded --list-only` confirmed
UUID `AF97D617-…`. `log show` recorded these Xid 56 events just after
the first display submission:

```text
CMDre 00000000 0000209c 00000000 00000004 00000002
CMDre 00000001 00000200 00000000 00000005 0000001d
```

Core rejected `HEAD_SET_CONTROL_CURSOR` at `0x209c` with
`INVALID_ARG`. The packet set both ENABLE and FORMAT to zero.
Window 0 rejected `UPDATE` at `0x0200` with `INVALID_STATE`.
The specific condition encoded by Window error `0x1d` is unverified.
Both exception reasons had cleared by the timeout snapshot. The head 0
frame count advanced from `0x1f3a` to `0x1f49` in 250 ms while Core
waited. The raw supervisor event samples were all zero and the RM
interrupt status, mask, and enable were `0x0`, `0x178`, and `0x100`.
[Turing exception reason and raster registers](https://github.com/NVIDIA/open-gpu-doc/blob/master/manuals/turing/tu102/dev_display_withoffset.ref.txt)
· [Channel method definitions](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/class/clc57d.h#L830-L843)

Core now disables the cursor with the defined A8R8G8B8 format (`0xcf`).
Both packets are prepared up front. The driver waits for the Core update
to retire and establish Window ownership before submitting the first
Window update. Both updates run without an interlock. The existing Window
completion check waits for a fresh scan boundary before publication.
[Window ownership](https://github.com/NVIDIA/open-gpu-doc/blob/master/classes/display/README.txt)
· [Initial submission](../kernel/nv-display/src/modeset.rs#L740)

Offline verification used the same two Cargo commands above and passed
19 `nv-display` tests and 17 `nv-xnu` tests. The new regression test
holds Core in `WAIT_FOR_UPD` with GET at PUT and verifies that the
driver times out without posting Window or publishing scanout.
Hardware verification requires the eight color bars and the
`NVDDisplay` IORegistry property.

| Command | Result |
| --- | --- |
| `bash tools/build-kext.sh --verify` | 429/429 kernel symbols resolved. Zero vector, MMX, or red-zone findings. |
| `PKGROOT="$HOME/nvd-build/pkgroot-core-cursor-fix" bash package/stage.sh --no-build --require-firmware` | 12 files verified. |
| `bash package/install.sh --dry-run --pkgroot "$HOME/nvd-build/pkgroot-core-cursor-fix" --volume-root "$nvd_fix_volume"` | Passed with an empty temporary target directory. |
| `xcrun dwarfdump --uuid "$HOME/nvd-build/pkgroot-core-cursor-fix/Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore"` | `0BA6A563-A34C-3602-9E50-65680C97FF67` (x86_64). |

## First Window binding on the running DP raster

At 23:31:28 on 2026-12-09, the loaded UUID was `0BA6A563-…`.
`log show` reported no Xid 56 for the cursor or Window in that attempt.
Core reached `PUT=GET=0xa8` and timed out in `WAIT_FOR_UPD`. Window
had `PUT=GET=0`. Supervisor main and raw events were zero. The raster
frame count advanced from `0x1475` to `0x1484` during the wait, and
`ioreg -r -n NVDCore -l` had no `NVDDisplay`.

For a DP connector already routed to an active head, Stage 2 checks
that RM reports the assigned SOR and the DP link still passes the existing
lock checks. It measures active dimensions from `RG_RASTER_ACTIVE`
and refresh over at least four frame intervals from `RG_DPCA`.
It uses the closest supported EDID timing with the same dimensions and
refresh within 2%. The first Core batch then sets Window ownership and
usage bounds and submits `UPDATE`. This preserves the running raster,
pixel clock, and SOR programming. The existing full modeset applies
when the measurement or match is unavailable.
[Active raster register](../core/nv-core/src/gpu/display_channels.rs#L317)
· [Turing raster counter](https://github.com/NVIDIA/open-gpu-doc/blob/master/manuals/turing/tu102/dev_display_withoffset.ref.txt)
· [Window binding methods](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/class/clc57d.h#L333)

The binding-only packet occupies 32 bytes. A first Core failure at
`PUT=0x20` means the attempt reached that packet. A failure at
`PUT=0xa8` means the full modeset was selected. Successful presentation
still requires the eight color bars and `NVDDisplay` on the physical card.

The Cargo commands above passed 20 `nv-display` tests and 18 `nv-xnu`
tests. Coverage includes an active DP raster at 60 Hz, Window 3
on head 2, and the full modeset when the EDID dimensions or refresh
do not match.

| Command | Result |
| --- | --- |
| `bash tools/build-kext.sh --verify` | 429/429 kernel symbols resolved. Zero vector, MMX, or red-zone findings. |
| `PKGROOT="$HOME/nvd-build/pkgroot-efi-raster" bash package/stage.sh --no-build --require-firmware` | 12 files verified. |
| `bash package/install.sh --dry-run --pkgroot "$HOME/nvd-build/pkgroot-efi-raster" --volume-root "$nvd_raster_volume"` | Passed with an empty temporary target directory. |
| `xcrun dwarfdump --uuid "$HOME/nvd-build/pkgroot-efi-raster/Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore"` | `B16D9416-F49C-350B-A409-B92E234BEE6B` (x86_64). |

## EFI console geometry fallback

At 23:42:09 on 2026-12-09, `kmutil showloaded --list-only` confirmed
`B16D9416-…`. The log contained no successful active raster measurement.
Core again reached `PUT=GET=0xa8` on the full modeset path and
timed out with `CHN_STATUS=0xa00c0007`. Window PUT remained zero and
the frame counter advanced from `0x1977` to `0x1986`. The binding-only
packet was not exercised. `ioreg -p IOService -r -n .Display_boot -d 1 -l -w0`
reported nominal dimensions 1920×1080 and no nominal refresh in
`IOFBConfig`; the dimensions are the first two fields of the SDK's
`IODisplayModeInformation`.

If the active raster register is unreadable or reports invalid
dimensions, Stage 2 can now get dimensions from the XNU boot console.
The HAL uses `IOPlatformExpert::getConsoleInfo` and validates that the
entire console surface lies inside this GPU's PCI BAR1 before returning
its size. The reduced packet still requires the active DP route, the
verified link, a running frame counter, and an EDID timing match. The
trace records the raw raster read and whether it used console geometry.
Hardware validation of the fallback and first frame is pending.
[XNU console check](../kernel/kext/NVDCore/NVDXnuHal.cpp)
· [Existing EFI framebuffer implementation](../kernel/kext/NVDFramebuffer/NVDFramebuffer.cpp#L64)

The Cargo commands above passed 20 `nv-display` tests and 18
`nv-xnu` tests. The integration mock reaches the 32-byte Core packet
with a valid raster register, with the register zero, and with its
MMIO read denied while console geometry is available.

| Command | Result |
| --- | --- |
| `bash tools/build-kext.sh --verify` | 430/430 kernel symbols resolved. Zero vector, MMX, or red-zone findings. |
| `PKGROOT="$HOME/nvd-build/pkgroot-efi-console" bash package/stage.sh --no-build --require-firmware` | 12 files verified. |
| `bash package/install.sh --dry-run --pkgroot "$HOME/nvd-build/pkgroot-efi-console" --volume-root "$nvd_console_volume"` | Passed with an empty temporary target directory. |
| `xcrun dwarfdump --uuid "$HOME/nvd-build/pkgroot-efi-console/Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore"` | `847E989B-F185-3241-99FE-CA33DE1FF13C` (x86_64). |

## Boot framebuffer mode from IORegistry

At 23:51:29 on 2026-12-09, UUID `847E989B-…` logged
`RG_RASTER_ACTIVE=Ok(0) geometry=None from_console=false`.
The platform console path did not supply validated dimensions. Core
again stalled at `PUT=GET=0xa8` and the frame counter advanced by 15.

`ioreg -p IOService -a -l -r -n GFX0 -d 3` on the same boot shows
`.Display_boot` directly under PCI `10de:1f08`. Decoding its
`IOFBConfig/IOFBModes/DM` with the SDK's `IODisplayModeInformation`
layout yielded one 36-byte mode, 1920×1080, refresh zero, flags `0xb`.
The HAL now uses that direct child's single mode if the platform console
check fails. Refresh still comes from the live raster counter and the DP
timing must match EDID before the 32-byte Core update is selected. The
live property was verified. Kernel consumption and presentation remain
pending hardware validation.
[HAL mode lookup](../kernel/kext/NVDCore/NVDXnuHal.cpp)

The two Cargo commands above passed 20 and 18 tests respectively.

| Command | Result |
| --- | --- |
| `bash tools/build-kext.sh --verify` | 435/435 kernel symbols resolved. Zero vector, MMX, or red-zone findings. |
| `PKGROOT="$HOME/nvd-build/pkgroot-boot-framebuffer" bash package/stage.sh --no-build --require-firmware` | 12 files verified. |
| `bash package/install.sh --dry-run --pkgroot "$HOME/nvd-build/pkgroot-boot-framebuffer" --volume-root "$nvd_fb_volume"` | Passed with an empty temporary target directory. |
| `xcrun dwarfdump --uuid "$HOME/nvd-build/pkgroot-boot-framebuffer/Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore"` | `C1E6AA86-3B6D-3365-B2EC-5DB4CDB18D19` (x86_64). |

## RM display change and update synchronization

At 23:57:54 on 2026-12-09, UUID `C1E6AA86-…` took the boot
framebuffer path with `geometry=Some((1920, 1080))` and measured
60,074 mHz. Core consumed the 32-byte binding packet (`PUT=GET=0x20`)
and still timed out in `WAIT_FOR_UPD`. Window PUT remained zero.
The frame counter advanced by 15 and no supervisor event or Xid 56
was recorded during the attempt. Verified with `log show`,
`kmutil showloaded --list-only`, and `ioreg -r -n NVDCore -l`.

R580 NVKMS notifies RM of display change start and end with
`0x007302a4`. The public header specifies that this control also
performs synchronization. Its normal Core update clears the
interlock flags when submitting separately and requests
`UPDATE.RELEASE_ELV`. Stage 2 now uses both notifications and submits
the independent Core and Window updates with their interlocks cleared
and `RELEASE_ELV` set. It sends END after a successful START even
if a channel times out. A failed START stops before channel submission.
The boot raster Core packet is now 48 bytes (`PUT=0x30` for a fresh
channel). The full modeset packet is 184 bytes (`PUT=0xb8`).
Hardware completion remains unverified.
[DISPLAY_CHANGE ABI](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/ctrl/ctrl0073/ctrl0073specific.h#L1539)
· [R580 modeset notification](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/nvidia-modeset/src/nvkms-rm.c#L2041)
· [R580 Core update encoding](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/nvidia-modeset/src/nvkms-evo3.c#L2823)
· [R580 modeset update flags](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/nvidia-modeset/src/nvkms-evo.c#L524)

The two Cargo commands above passed 20 and 18 tests respectively.
The mock checks that START precedes PUT and END balances it after
both successful presentation and a Core timeout.

| Command | Result |
| --- | --- |
| `bash tools/build-kext.sh --verify` | 435/435 kernel symbols resolved. Zero vector, MMX, or red-zone findings. |
| `PKGROOT="$HOME/nvd-build/pkgroot-display-change" bash package/stage.sh --no-build --require-firmware` | 12 files verified. |
| `bash package/install.sh --dry-run --pkgroot "$HOME/nvd-build/pkgroot-display-change" --volume-root "$nvd_sync_volume"` | Passed with an empty temporary target directory. |
| `xcrun dwarfdump --uuid "$HOME/nvd-build/pkgroot-display-change/Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore"` | `62E99C4C-8ADE-373D-8E97-137827DE2594` (x86_64). |

## First flip on an already armed Window

At 00:09:34 on 2026-12-10, UUID `62E99C4C-…` measured the EFI raster
at 1920×1080 and 60,315 mHz. RM accepted `DISPLAY_CHANGE START`.
Core consumed all 48 bytes (`PUT=GET=0x30`) and stayed in
`WAIT_FOR_UPD`, with supervisor main `0x10` and no Window submission.
The frame counter advanced by 15 during the 250 ms wait.
`DISPLAY_CHANGE END` received no reply within two seconds and the
next hot-plug RPC also timed out. The user saw a black flash followed
by No Signal. The exact instant of signal loss was not measured.
Verified with `kmutil showloaded --list-only` and `log show`.

The change that added the RM bracket and `RELEASE_ELV` is reverted.
When the EFI DP timing is usable, Stage 2 checks the armed Core SOR
route, Window owner, and armed Window size and pixel format. A match
allows the first Window flip to run without a Core UPDATE. The driver
also checks the armed Window context after completion and a fresh scan
event, before publishing `NVDDisplay`. If the boot Window cannot be
confirmed, the existing Core binding path still applies. The armed
cache and presentation on the physical RTX 2060 remain unverified.
[Turing armed register banks](https://github.com/NVIDIA/open-gpu-doc/blob/master/manuals/turing/tu102/dev_display_withoffset.ref.txt)
· [Window methods](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/class/clc57e.h)
· [HAL validation](../kernel/nv-xnu/src/display.rs)

The two Cargo commands above passed 20 and 19 tests respectively.
The new mock presents a frame with only Window PUT and verifies that
a Window that retains the firmware context cannot publish scanout.

| Command | Result |
| --- | --- |
| `bash tools/build-kext.sh --verify` | 435/435 kernel symbols resolved. Zero vector, MMX, or red-zone findings. |
| `PKGROOT="$HOME/nvd-build/pkgroot-armed-window" bash package/stage.sh --no-build --require-firmware` | 12 files verified. |
| `bash package/install.sh --dry-run --pkgroot "$HOME/nvd-build/pkgroot-armed-window" --volume-root "$nvd_win_volume"` | Passed with an empty temporary target directory. |
| `xcrun dwarfdump --uuid "$HOME/nvd-build/pkgroot-armed-window/Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore"` | `AD93A0D6-B3E0-31CC-AA43-33AEA5B2C756` (x86_64). |

## Retain the firmware's surface layout during the flip

At 00:17:34 on 2026-12-10, UUID `AD93A0D6-…` measured the live raster at
1920×1080 and 59,416 mHz. Window 0 was armed on head 0, SOR 1 DP-B,
with format A8R8G8B8 (`0xcf`). With Core bypassed, Window 0 reached
`GET=PUT=0x68`. GSP logged Xid 56 on method `0x200` (Window UPDATE),
reason 5 (INVALID_STATE), subcode `0x1d`. No `NVDDisplay` appeared in
IORegistry. The exact meaning of subcode `0x1d` is still unknown.

The previous packet replaced the firmware's `SET_PARAMS` with X8R8G8B8
and rewrote the input scaler and presentation configuration. The new
handoff validates the armed geometry, RGB format and pitch-linear storage.
It allocates scanout at the armed stride, then sends a 32-byte batch to
change the plane-0 ISO context and offset and submit an independent
Window UPDATE. Future flips of this Window use the same packet. A route
match with an incompatible layout stops before PUT. Each flip requires
a fresh scan event and the expected armed context.
[C57E method fields](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/class/clc57e.h)
· [Turing format pipeline](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/nvidia-modeset/src/nvkms-evo3.c#L4584)

The `nv-display` and `nv-xnu` Cargo suites passed 20 and 19 tests,
respectively. The armed-Window mock checks the packet, an 8192-byte
stride, incompatible storage and pitch, and rejection when the firmware
context stays armed. Presentation on the physical GPU is unverified.

| Command | Result |
| --- | --- |
| `bash tools/build-kext.sh --verify --with-firmware` | 435/435 kernel symbols resolved. Zero vector, MMX, or red-zone findings. |
| `PKGROOT="$HOME/nvd-build/pkgroot-efi-surface-flip" bash package/stage.sh --no-build --require-firmware` | 12 files verified. |
| `bash package/install.sh --dry-run --pkgroot "$HOME/nvd-build/pkgroot-efi-surface-flip" --volume-root "$nvd_dryrun_volume"` | Passed with an empty temporary target directory. |
| `xcrun dwarfdump --uuid "$HOME/nvd-build/pkgroot-efi-surface-flip/Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore"` | `631ED46A-3F0B-3F99-844C-25BF123220A1` (x86_64). |

## C5 packet and kickoff audit

The repeated `WAIT_FOR_UPD` timeout was not evidence of a missing host
supervisor command. The current fallback path waited for Core completion
before submitting Window, while the reference C5 commit kicks Core and
Window consecutively and waits only after both PUTs. The timeout snapshots
also showed Window PUT still zero, which is consistent with that ordering
mistake. Stage 2 now performs both PUTs before waiting for either channel.

The C5 Core encoder had also drifted in the Window format/usage bounds and
head usage bounds: `0x1ffff`, width-dependent usage, and `0x1004` were not
supported by the direct C5 reference, which uses `0x3ffff`, `0x120000`, and
`0x4`. The reference low output-resource fields use `0x41` plus polarity,
but a direct TU106 trace recorded `0x41` rejected at method `0x2004` and
`0xfc000041` accepted. The encoder therefore retains the public C5 low
fields while selecting `EXT_PACKET_WIN=NONE` (`0xfc000000`) for this TU106
handoff. The sequence also includes `RASTER_VERT_BLANK2` and
`VIEWPORT_POINT_OUT_ADJUST`. The Window encoder uses the reference C5 surface
method set; the TU106 cursor disable value `0xcf` remains because it has a
direct Xid observation.

Offline verification after this correction:

| Command | Result |
| --- | --- |
| `CARGO_TARGET_DIR="$HOME/nvd-build/diagnose-nv-display" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-display/Cargo.toml` | 20 passed. |
| `CARGO_TARGET_DIR="$HOME/nvd-build/diagnose-nv-xnu" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-xnu/Cargo.toml` | 19 passed. |
| `git diff --check` | Passed. |

This correction has not been loaded into the kext and has not been tested
on the physical RTX 2060. The armed-Window four-method optimization remains
separate and unverified on hardware; this change only corrects the normal
C5 packet and initial Core/Window submission ordering.

## Local log: armed Window error 0x4

A later local `log show` captured the physical run after the narrowed armed
handoff was staged. The log shows `reuse=true`, Window `PUT=0x20` and
`GET=0x20`, but GSP-RM reports Xid 56 on Window `UPDATE` with `ERR=0x4`:

```text
Stage 2 armed Window0 ... storage=Ok(10) format=Ok(cf) planar=Ok(80) pitch=Ok(8192) reuse=true
GSP-RM Xid=56 ... CMDre 00000001 00000200 00000000 00000005 00000004
Stage 2 Window(0) PUT=0x20 GET=Ok(20) CHN_STATUS=Ok(24040100) EXCEPT=Ok(10000080) ARG=Ok(0) ERR=Ok(4)
```

This rules out the previous hypothesis that Window was never submitted. The
armed packet had been `SET_CONTEXT_DMA_ISO`, `SET_OFFSET`,
`SET_INTERLOCK_FLAGS` (`0x0370`), then `UPDATE`; the nvdriver-core C5 encoder emits
`SET_PRESENT_CONTROL` (`0x0308`) and `UPDATE` for the Window commit and does not use
`0x0370` in this path. The armed packet now follows that method shape. The
new package is staged at `$HOME/nvd-build/pkgroot-armed-control-fix` with
NVDCore UUID `B7FC7CEF-F39E-398E-A680-8274182A1C34`.

The later physical run below still rejected UPDATE with the same subcode.
The original description of `0x0370` as speculative was incorrect. NVIDIA's
C57E header explicitly defines it, and R580's `UpdateWindow3` uses it together
with `SET_WINDOW_INTERLOCK_FLAGS` (`0x0374`). Its omission from the simpler
nvdriver-core encoder does not establish that the method is invalid.

## Public-source search: C57D/C57E and Xid interpretation

A public-source search was performed on 2026-12-10. The sources confirm that
Turing/TU106 uses display class C570 with Core C57D and Window C57E, and that
both channel `UPDATE` methods are at `0x0200`. The TU102 register manual names
the channel `WAIT_FOR_UPD` state. The cited sources do not establish a
mandatory Core-to-Window kickoff order. The public encoders emit complete
state followed by UPDATE. GET and notification completion implement the
software submission protocol.

The same search found no public definition for the meaning of Window
`ERR=0x4`, the earlier `ERR=0x1d`, or the phrase `INVALID_STATE` in the C57E
header. NVIDIA's archived Xid catalog labels Xid 56 broadly as a Display
Engine error; the current catalog uses a different schema, so its labels must
not be mixed with the archived one. Therefore the local Xid narrows the fault
to the display/window update path but does not decode the subcode.

The strongest remaining hypothesis is an incomplete GOP-to-C57 adoption:
the armed path changes to a fresh ContextDMA and offset, but does not adopt or
prove every firmware-owned state (surface/context, ELV, flip-lock, interlock,
and display instance-memory ownership). A Window GET=PUT plus Xid proves
command consumption, not successful scanout. The next hardware diagnostic
must capture the armed values and the new ContextDMA descriptor/hash entry
before and after UPDATE; another unexplained method should not be added first.

Public sources:

- [NVIDIA archived Xid catalog](https://docs.nvidia.com/deploy/xid-errors/archive/index.html)
- [NVIDIA current Xid catalog schema](https://docs.nvidia.com/deploy/xid-errors/analyzing-xid-catalog.html)
- [NVIDIA C57D header](https://raw.githubusercontent.com/NVIDIA/open-gpu-doc/9fdf5c4062007929d9f4e6cbad9c9771fe61b880/classes/display/clc57d.h)
- [NVIDIA C57E header](https://raw.githubusercontent.com/NVIDIA/open-gpu-doc/9fdf5c4062007929d9f4e6cbad9c9771fe61b880/classes/display/clc57e.h)
- [nvdriver-core display channel mapping](https://raw.githubusercontent.com/nvdriver/nvdriver-core/main/nv-core/src/gpu/display_channels.rs)
- [nvdriver-core pushbuffer encoder](https://raw.githubusercontent.com/nvdriver/nvdriver-core/main/nv-core/src/gpu/nvdisp_pushbuf.rs)
- [Linux Nouveau Turing display initialization](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/gpu/drm/nouveau/nvkm/engine/disp/gv100.c)

## Final TU106 packet correction package

The direct TU106 trace takes precedence over the generic C5 low-field
reference for `HEAD_SET_CONTROL_OUTPUT_RESOURCE`: the final encoder uses
`0xfc000041` (or the corresponding polarity bits), selecting
`EXT_PACKET_WIN=NONE`. The final package was built and staged after this
correction:

| Item | Result |
| --- | --- |
| Package | `$HOME/nvd-build/pkgroot-armed-control-tu106` |
| NVDCore UUID | `6EEE4025-0752-3539-9FB6-A0BCF1EEAEB3` (x86_64) |
| `bash tools/build-kext.sh --verify` | 435/435 symbols; static verification passed. |
| `nv-display` tests | 20 passed. |
| `nv-xnu` tests | 19 passed. |
| `git diff --check` | Passed. |

The later physical run below confirms that this package was loaded.

## Repeated Window rejection and state capture

At 02:19:35 on 2026-12-10, `kmutil showloaded --list-only` confirmed
`6EEE4025-0752-3539-9FB6-A0BCF1EEAEB3`. Local `log show` recorded
1920×1080 at 60,291 mHz, an 8192-byte firmware pitch, and `reuse=true`.
Window UPDATE again raised Xid 56, reason 5 and subcode `0x4`, with
`GET=PUT=0x20`. The `SET_PRESENT_CONTROL` change did not resolve the
failure. The Core output-resource correction is outside this execution path.

The next diagnostic build records the C57E ASSEMBLY and ARMED banks before
Window PUT and after a completion failure. It includes all six ISO handles,
the semaphore, notifier, ILUT and TMO context handles, geometry, composition,
presentation and interlocks. It also records FE_INST_MEM0/1 and PBCLIENT.
These reads distinguish unadopted ASSEMBLY state and stale firmware context
references from a wrong instance-memory or channel-client configuration.
The interpretation of subcode `0x4` remains unverified.

Each descriptor/hash write now reads back the ordinary VRAM words and
stops before PUT on a mismatch. The log contains the verified instance base,
offset and data. The host regression injects a write that reports success
while corrupting the scanout descriptor and confirms that neither channel
receives PUT and the PRAMIN mapping is restored.
[TU102 method banks and instance registers](https://github.com/NVIDIA/open-gpu-doc/blob/master/manuals/turing/tu102/dev_display_withoffset.ref.txt)
· [C57E methods](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/class/clc57e.h)
· [R580 Window updates](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/nvidia-modeset/src/nvkms-evo3.c#L2890)

This build adds diagnostics and detects instance-memory write failures.
Successful physical presentation is still pending.

| Command | Result |
| --- | --- |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-display" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-display/Cargo.toml` | 20 passed. |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-xnu-host" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-xnu/Cargo.toml` | 20 passed. |
| `bash tools/build-kext.sh --verify --with-firmware` | 435/435 symbols resolved, zero SIMD/MMX/red-zone findings. |
| `PKGROOT="$HOME/nvd-build/pkgroot-window-state" bash package/stage.sh --no-build --require-firmware` | 12 files verified. |
| `bash package/install.sh --dry-run --pkgroot "$HOME/nvd-build/pkgroot-window-state" --volume-root "$nvd_state_volume"` | Passed on an empty temporary target. |
| `xcrun dwarfdump --uuid "$HOME/nvd-build/pkgroot-window-state/Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore"` | `1587D89A-F3AE-36EB-9328-E01DBF31205D` (x86_64). |

## Retain diagnostics independently of the kernel log

On the next boot, `kmutil showloaded --list-only` confirmed UUID
`1587D89A-F3AE-36EB-9328-E01DBF31205D`. `nvd-smi --json` returned
6144 MiB VRAM and live temperature and power readings. The user reported
another frozen image. `log show --last boot --info --debug` contained no
NVDCore diagnostic lines from that boot. A privileged `dmesg` read also
contained no NVDCore lines by the time it was collected. The new Window
snapshot was therefore unavailable, and this run's subcode is unverified.

DisplaySession now retains up to 16 KiB of diagnostic text per startup
attempt. NVDCore copies it into the `NVDDisplayDiagnostics` OSData property
after startup and on display-poll transitions, including failure. The copy
holds the existing session lock and the property owns its own bytes.
The snapshot remains readable with IORegistry after scanout fails.
Channel timeouts and fresh-scan-event timeouts both retain the post-failure
Window state. The host test checks retained pre/post state and the final
failure message after a timeout, and confirms that telemetry leaves it intact.

The boot-timing hypothesis is still unverified. `NVDCore::bootFirmware`
opens the PCI provider before starting GSP and display setup. The measured
failure on the earlier candidate occurs when changing the EFI Window's
surface. The retained PBCLIENT, instance registers and both method banks
are intended to test that handoff.

Read the property without accessing PCI from userspace using
`ioreg -a -r -n NVDCore -l`. Its plist data value contains UTF-8 text.
Successful physical presentation remains pending.

| Command | Result |
| --- | --- |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-xnu-host" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-xnu/Cargo.toml` | 20 passed, including retained diagnostics after scanout failure. |
| `bash tools/build-kext.sh --verify --with-firmware` | 435/435 symbols, zero SIMD/MMX/red-zone findings. |
| `PKGROOT="$HOME/nvd-build/pkgroot-retained-display-state" bash package/stage.sh --no-build --require-firmware` | 12 files verified. |
| `bash package/install.sh --dry-run --pkgroot "$HOME/nvd-build/pkgroot-retained-display-state" --volume-root "$nvd_retained_volume"` | Passed on an empty temporary target. |
| `xcrun dwarfdump --uuid "$HOME/nvd-build/pkgroot-retained-display-state/Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore"` | `47ACEBBB-72CF-3190-82D0-747F2515361F` (x86_64). |

## Retained TU106 Window state, VRAM scanout, and C57E update fixes

`kmutil showloaded --list-only` confirmed `47ACEBBB-72CF-3190-82D0-747F2515361F`,
and `ioreg -r -c NVDCore -d 1 -w0 -a` captured the live `NVDDisplayDiagnostics`
dump from the failed `nvd-fwload --level 9` run. It confirmed:

- `FE_INST_MEM0/1` (`0x9`, `0x173d6`) and `PBCLIENT_WIN0` (`0x3fff`) matched the
  reserved 64 KiB instance block (`0x173d60000`) and client handle (`0xc1dfffff`).
- After `NVC57E` channel allocation, `ASSEMBLY` was reset to `size=0`,
  `storage=0` (block-linear), `params=0xe9`, `pitch=0`, `size_in=0`,
  `size_out=0`, while `ARMED` retained EFI's running layout (`1920x1080`,
  `storage=0x10`, `params=0xcf` [A8R8G8B8], `pitch=0x80` [8192 bytes],
  `input_scaler=0x11`, `composition=0x10000` [BYPASS_ENABLE]). Because
  `NVC57E_UPDATE` validates `ASSEMBLY`, the 4-method narrowed packet failed
  with `ERR=0x4`.
- The scanout ContextDMA descriptors (`0x2040` / `0x2060`) used `w0=0x7`
  (`NV_DMA_TARGET_NODE_PHYSICAL_PCI_COHERENT`, system memory). R580
  `nvkms-surface.c:402-450` and `nvidia_rs_modeset.c:1775-1920` require
  discrete GPUs to scan out ISO surfaces from VRAM
  (`NV_DMA_TARGET_NODE_PHYSICAL_NVM`, `w0=0x5`). This explains the earlier
  `ERR=0x1d` failures on every full-packet Window submission.
- `NVC57E_UPDATE` (`0x0200`) previously sent `0` (`RELEASE_ELV_FALSE`) instead
  of `1` (`RELEASE_ELV_TRUE`, `clc57e.h:53-56`, `nvkms-evo3.c:2900,2918`) and
  omitted the Turing C57E identity FMT matrix (`0x0400..0x042c`,
  `nvkms-evo3.c:110,4637`) and `SET_WINDOW_INTERLOCK_FLAGS` (`0x0374`).
- `NV_PDISP_FE_CHNSTATUS_WIN(0)` read `0x24040100` (`STATE=IDLE`,
  `UPD_STATE=IDLE`, `METHOD_EXEC=IDLE`, `WRITE_PENDING=NO`, `METHOD_FIFO=EMPTY`,
  with `STATUS_READ_PENDING` bit 26 set). `DMA_BUSY` previously masked bit 26,
  which would prevent idle detection even after a clean `UPDATE`.

Stage 2 now allocates scanout surfaces in contiguous VRAM below the display
instance block, paints the eight color bars via PRAMIN + `FB_FLUSH` with
readback verification, binds them with `Aperture::Vram` (`w0=0x5`), emits the
complete C57E flip packet (preserving EFI's armed pitch and format, setting the
identity FMT matrix, composition bypass, zero interlocks, and
`UPDATE=RELEASE_ELV_TRUE`), and excludes bit 26 (`STATUS_READ_PENDING`) from
`DMA_BUSY`.

### Hardware verification on RTX 2060 (2026-12-10)

`kmutil showloaded --list-only` confirmed `NVDCore` UUID
`3394F234-5BC5-3671-A12A-9F5350D96D68`. After `sudo /usr/local/bin/nvd-fwload --level 9`,
`ioreg -r -c NVDCore -d 1 -w0 -a` confirmed both live `NVDDisplay` publication
and clean completion in `NVDDisplayDiagnostics`:

- `NVDDisplay`: `DisplayID=0x400` (1024), `Width=1920`, `Height=1080`,
  `Stride=8192`, `RefreshMilliHz=60000`, `EDID=<384 bytes>`.
- `Stage 2 scanout VRAM base=0x1734f0000` / `0x172c80000` (`0x870000` bytes,
  pitch 8192) verified; ContextDMA descriptors `[5, 1734f00, 0, 173d5ff, 0]`
  and `[5, 172c800, 0, 1734eff, 0]` (`PHYSICAL_NVM`).
- `Window(0)` before PUT reported `chn_status=0x24040100` (confirming bit 26
  `STATUS_READ_PENDING` is set while idle on TU106) and `fmt_bounds=0x3b7`,
  `usage_bounds=0x110780`.
- `Stage 2 display ready connector=0x400 DpB 1920x1080 refresh=60000 mHz pitch=8192 vram=0x1734f0000`,
  with no Xid 56 or channel timeout.

| Command | Result |
| --- | --- |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-display" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-display/Cargo.toml` | 20 passed. |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-xnu-host" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-xnu/Cargo.toml` | 20 passed (verifies VRAM scanout `w0=5`, PRAMIN bars, full C57E packet with `RELEASE_ELV_TRUE`, and `0x24040100` idle wait). |
| `bash tools/build-kext.sh --verify --with-firmware` | 435/435 symbols resolved, zero SIMD/MMX/red-zone findings. |
| `PKGROOT="$HOME/nvd-build/pkgroot-vram-window-fix" bash package/stage.sh --no-build --require-firmware` | 12 files verified. |
| `bash package/install.sh --dry-run --pkgroot "$HOME/nvd-build/pkgroot-vram-window-fix" --volume-root "$tmpvol"` | Passed on an empty temporary target. |
| `xcrun dwarfdump --uuid "$HOME/nvd-build/pkgroot-vram-window-fix/Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore"` | `3394F234-5BC5-3671-A12A-9F5350D96D68` (x86_64). |

## Initialize Window ASSEMBLY during the EFI handoff

On 2026-12-10, the retained IORegistry snapshot from the loaded UUID
`47ACEBBB-72CF-3190-82D0-747F2515361F` showed the following values before
the first Window PUT.

| C57E state | ASSEMBLY | ARMED |
| --- | --- | --- |
| SET_SIZE | `0` | `0x04380780` (1920×1080) |
| SET_STORAGE | `0` | `0x10` (pitch-linear) |
| SET_PARAMS | `0xe9` | `0xcf` (A8R8G8B8) |
| SET_PLANAR_STORAGE(0) | `0` | `0x80` (8192-byte pitch) |
| SET_SIZE_IN / SET_SIZE_OUT | `0` | `0x04380780` |
| SET_CONTEXT_DMA_ISO(0) | `0` | `0x45564144` |
| Input scaler / composition | `0x11` / `0x10000` | `0x11` / `0x10000` |

The instance registers reported target/status `0x9` and address `0x173d6`,
matching the reserved VRAM block at `0x173d60000`. PBCLIENT was `0x3fff`,
matching the display client's low 14 bits. Descriptor and hash writes read
back successfully. The new scanout handle was `0xcaf0000a`. After UPDATE,
ASSEMBLY held that handle while ARMED retained `0x45564144`; the geometry
and pitch in ASSEMBLY were still zero. GET reached PUT `0x20`, EXCEPTERR
was `0x4`, and `NVDDisplay` was absent.

The four-method handoff incorrectly assumed that the valid ARMED surface
layout initialized the new channel's ASSEMBLY state. The driver now emits
the complete C57E surface packet, including size, storage, format, pitch and
input/output size, on the EFI route. BootWindowLayout supplies the armed
pitch and RGB format to ActiveDisplay, which uses them on subsequent flips.
For this measured boot the first packet is 80 bytes (`PUT=0x50`) and
uses A8R8G8B8 with an 8192-byte stride. The retained diagnostics also capture
the FMT matrix and color-pipeline controls to investigate any remaining
pipeline differences.
[C57E method definitions](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/580.178.04/src/common/sdk/nvidia/inc/class/clc57e.h)
· [TU102 ASSEMBLY and ARMED banks](https://github.com/NVIDIA/open-gpu-doc/blob/master/manuals/turing/tu102/dev_display_withoffset.ref.txt)

The host mock now starts with the measured empty ASSEMBLY geometry and
format `0xe9`, applies the submitted methods and validates the resulting
surface at UPDATE. It covers both supported boot RGB formats, the 8192-byte
firmware stride, incompatible storage/pitch and a surface that fails to latch.
The specific numerical interpretation of subcode `0x4` and successful
physical presentation after this correction remain unverified.

| Command | Result |
| --- | --- |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-display" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-display/Cargo.toml` | 20 passed. |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-xnu-host" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-xnu/Cargo.toml` | 20 passed, including initialization of ASSEMBLY from the boot layout. |
| `bash tools/build-kext.sh --verify --with-firmware` | 435/435 symbols, zero SIMD/MMX/red-zone findings. |
| `PKGROOT="$HOME/nvd-build/pkgroot-window-layout" bash package/stage.sh --no-build --require-firmware` | 12 files verified. |
| `bash package/install.sh --dry-run --pkgroot "$HOME/nvd-build/pkgroot-window-layout" --volume-root "$nvd_layout_volume"` | Passed on an empty temporary target. |
| `xcrun dwarfdump --uuid "$HOME/nvd-build/pkgroot-window-layout/Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore"` | `6DF455BD-5DBC-3A86-8AFF-790340504073` (x86_64). |

## Turing BAR1 1:1 identity mapping and live desktop scanout

On UUID `3394F234-5BC5-3671-A12A-9F5350D96D68`, Stage 2 display succeeded on
the physical RTX 2060 (TU106) and displayed the eight static color bars because:

1. Booting GSP-RM installs GSP-RM's own BAR1 root (`static_info.bar1_pde`),
   disconnecting CPU BAR1 writes from macOS `WindowServer` (`.Display_boot` /
   `IONDRVFramebuffer`) until host BAR1 page tables are programmed.
2. Stage 2 carved a fresh VRAM buffer at `0x1734f0000`, painted the eight color
   bars into it, and flipped `Window(0)` to that buffer instead of the
   BAR1-backed boot framebuffer region.

Changes:

- **Turing MMU v2 BAR1 1:1 identity mapping (`kernel/nv-xnu/src/display.rs`)**:
  follows `reference/nvdriver/src/nvidia/kernel/ga10x_mem.rs:bar1_identity` /
  `bar1_check`, `reference/nvdriver/src/nvidia/src/gpu/ga10x_gsp.rs:VfTlbInvalidate::TuringBar1`,
  and R580 `tu102/dev_vm.h` (`0xb830a0` / `0xb830a4` / `0xb830b0`, command
  `0x800000c5`). Builds PD1, PD2, and PD0 (2 MiB VRAM PTEs covering
  `bar1_identity_extent(bar1_size, fb_length)`, 64 MiB on this TU106) below the
  display instance block, updates `static_info.bar1_pde`, invalidates the BAR1
  TLB, verifies PRAMIN↔BAR1 read/write at `max(heap_base, console_end) + 4 KiB`
  using a transient BAR1 map, and rolls back `bar1_pde` on any failure.
- **Boot console BAR1 offset & live desktop adoption (`NVDXnuHal.cpp`,
  `kernel/nv-display/src/modeset.rs`, `kernel/nv-xnu/src/display.rs`)**:
  exposes `nvd_xnu_boot_console_info` (`PE_Video` BAR1 offset, geometry,
  stride) and adds `MemoryUse::BootScanout(ScanoutLayout)` for `buffers[0]`
  when reusing the armed boot Window. When BAR1 1:1 identity is active,
  `buffers[0]` adopts VRAM `[bar1_offset .. bar1_offset + bytes)` (falling back
  to `0` inside the 16 MiB GOP reservation if `PE_Video` is unavailable)
  without overwriting its pixels with color bars, while `buffers[1]` stays a
  distinct high-VRAM allocation.
- **Hardware verification on RTX 2060 (2026-12-10, UUID `698376AE-6E48-36F5-92CD-EA492DE2C160`)**:
  after `sudo /usr/local/bin/nvd-fwload --level 9`, `ioreg -r -c NVDCore -a`
  confirmed live BAR1 identity mapping, live desktop VRAM scanout, and
  `NVDDisplay` publication with zero errors:
  - `Stage 2 BAR1 identity mapped bytes=0x4000000 root=0x177454000 pd1=0x173d50000 pd0=0x173d52000 check=0x6a102b1a/0x51de0ba1`
  - `Stage 2 live desktop scanout VRAM base=0x0 bytes=0x870000 pitch=8192 bar1_mapped=0x4000000 console=None`
  - `Stage 2 instmem verified base=0x173d60000 offset=0x2040 words=[5, 0, 0, 86ff, 0]`
  - `Stage 2 display ready connector=0x400 DpB 1920x1080 refresh=60000 mHz pitch=8192 vram=0x0`
  - `NVDDisplay`: `DisplayID=1024`, `Width=1920`, `Height=1080`, `Stride=8192`, `RefreshMilliHz=60000`, `EDID=<384 bytes>`.
  - User confirmed the live macOS desktop renders and updates normally without freezing after `nvd-fwload --level 9`.

| Command | Result |
| --- | --- |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-display" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-display/Cargo.toml` | 21 passed (includes `MemoryUse::BootScanout` selection when reusing armed boot Window). |
| `CARGO_TARGET_DIR="$HOME/nvd-build/nv-xnu-host" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-xnu/Cargo.toml` | 22 passed (includes Turing MMU v2 page-table walker, live boot desktop pixel preservation, and BAR1 rollback fallback). |
| `bash tools/build-kext.sh --verify --with-firmware` | 435/435 symbols resolved, zero SIMD/MMX/red-zone findings. |
| `PKGROOT="$HOME/nvd-build/pkgroot-live-desktop" bash package/stage.sh --no-build --require-firmware` | 12 files verified. |
| `bash package/install.sh --dry-run --pkgroot "$HOME/nvd-build/pkgroot-live-desktop" --volume-root "$(mktemp -d)"` | Passed on an empty temporary target. |
| `xcrun dwarfdump --uuid "$HOME/nvd-build/pkgroot-live-desktop/Library/Extensions/NVDCore.kext/Contents/MacOS/NVDCore"` | `698376AE-6E48-36F5-92CD-EA492DE2C160` (x86_64). |
