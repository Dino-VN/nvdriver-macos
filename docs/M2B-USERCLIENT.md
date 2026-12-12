# M2b NVDUserClient

`NVDCore` publishes a type-0 `NVDUserClient` for each IOKit connection. The task that opened the connection owns its RM roots, object handles, mapping cookies and event IDs. Rust uses the same `nvd-uapi` wire codecs as `librmapi`. The provider lock serializes dispatch with firmware session publication and teardown.

- `CARD_INFO` reports one card per service, including PCI BDF and the two XNU BAR descriptors. Version negotiation reports `580.178.04`. Root, device and subdevice allocation and free work before GSP starts. The GPU name, architecture, PCI information and framebuffer metadata are handled locally. An active level-9 session contributes VRAM capacity and heap bounds from `GET_GSP_STATIC_INFO`.
- When GSP is active, the temperature, clock, power and utilization controls used by `nvd-smi` send bounded read-only queries using the firmware's internal client and subdevice handles. The queue checks reply function and sequence, then the dispatcher checks the control header and payload length. Unsupported telemetry returns `NV_ERR_NOT_SUPPORTED`.
- CPU system-memory objects have pageable XNU backing. A map request validates the byte range and returns a connection-local cookie and address key. `clientMemoryForType` decodes the cookie through `nvd-uapi`, exposes only that range to the owning task and applies read-only protection when requested. Each cookie tracks one `IOMemoryMap` for revocation. RM unmap, subtree free, connection close and provider stop release their mappings. Duplication and explicit sharing work for system-memory objects between roots on one connection.
- The event cookie maps a per-connection `IOSharedDataQueue`. The driver owns the registered Mach notification port and allocates and frees event IDs. With event delivery stubbed, `RM_GET_EVENT_DATA` reports an empty queue and leaves the supplied user pointer untouched.

For alloc and control, the combined header and payload are inline through 4,096 bytes. Larger calls carry an exact-size header. Rust checks the selector, lengths and scalar counts, caps parameter copies at 256 KiB and checks address arithmetic. C++ checks the user address range and prepares an `IOMemoryDescriptor` in the owning task. Rust receives kernel scratch memory. The adapter completes the descriptor after the call and writes parameter bytes back on RM success. The reply header carries the RM status.

## Verification

```sh
PATH="$HOME/.cargo/bin:$PATH" CARGO_TARGET_DIR="$HOME/nvd-build/nv-xnu-host" \
    cargo test --manifest-path kernel/nv-xnu/Cargo.toml
bash tools/build-kext.sh --verify
cmp "$HOME/nvd-build/firmware/gsp_tu10x.bin" \
    "$HOME/nvd-build/NVDCore.kext/Contents/Resources/gsp_tu10x.bin"
```

- All 10 host tests passed. They cover the card/version/allocate/control/free sequence, bad sizes and scalars, CPU map and share ownership, event stubs, and a 16,916-byte power query across both mock GSP ring wraps.
- The static kext check passed. `Info.plist` and the user-client class validated, all 421 public KPI symbols resolved, and the archive and kext each had zero XMM/YMM/ZMM, MMX and red-zone findings. Rust nightly reported its existing rebuilt-`core` future-compatibility warning.
- The bundled resource matched the staged R580 file byte for byte. The build bundles it automatically when present and reports when it is absent. `--with-firmware` requires the staged file.

## Live validation and graphics dependencies

The coordinator owns the first activation. Live `nvd-smi` needs the `10de:1f08` personality to attach and the matching R580 resource to reach the driver through `OSKextRequestResource`. Level 0 can exercise enumeration and local controls. Firmware telemetry needs `nvdbringup=9` and the `TU106 GSP ready` log. Live IOKit mappings, resource delivery, telemetry and teardown remain unverified.

VASpace, VRAM and virtual-memory allocation, channels and GPU DMA maps require the TU106 page-table, BAR aperture and FIFO paths. Those requests currently return an RM error. Nested-pointer controls, sharing between IOKit connections and GPU event delivery remain pending. Firmware staging through selector 14 returns `kIOReturnUnsupported`. Builds stage firmware through the bundle resource.
