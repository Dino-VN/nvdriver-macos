# IOAccelTask GPU mappings

The kernel-only calls in [NVDQueueBridge.hpp](../kernel/kext/NVDCore/NVDQueueBridge.hpp)
import a complete descriptor from the accelerator on the same PCI provider.
NVDCore requires a ready level 9 session for a new map. It accepts 4 KiB
aligned lengths through 64 MiB and fixed addresses in [64 GiB, 960 GiB).
[NVDXnuHal.cpp](../kernel/kext/NVDCore/NVDXnuHal.cpp) retains and prepares
the descriptor, then uses the device DMA mapper without a CPU alias.

[accel_maps.rs](../kernel/nv-xnu/src/accel_maps.rs) validates every DMA run
before publishing coherent, user-accessible pages with the requested read-only
or read/write protection. The first import creates a dedicated GPU RM root
and VASpace for the accelerator and IOAccelTask pair. Each successful map
returns a unique session token. Unmap checks both identities and consumes
the token even if invalidation fails. In that case the owner cannot map
again until RM confirms root teardown. If teardown still fails at stop,
the DMA command and backing remain wired and the driver blocks a new boot
of the GPU for this kernel session.

Type-8 queue RM clients have independent address spaces. Their channels
cannot yet submit work using these task VAs. Live IOAccel callbacks, IOMMU
behavior, GPU accesses and teardown on TU106 remain unverified.

## Offline checks

- `CARGO_TARGET_DIR="$HOME/nvd-build/bridge-work/host" "$HOME/.cargo/bin/cargo" test --manifest-path kernel/nv-xnu/Cargo.toml` passed 44 tests including five bridge tests for scatter mappings, permissions, owner isolation, range checks and failed invalidation or teardown.
- `NVD_BUILD="$HOME/nvd-build/bridge-work" bash tools/build-kext.sh --verify` passed without bundled firmware. All 442 symbols resolved, bundle libraries matched, and SIMD, MMX and red-zone checks were clean. Nightly still reports its existing core future-compatibility warning.
- `"$HOME/.cargo/bin/rustfmt" --edition 2024 --check --config skip_children=true kernel/nv-xnu/src/{accel_maps,ffi,gpu_rm,gpu_vm,gsp_boot}.rs` and `git diff --check -- kernel/kext/NVDCore kernel/nv-xnu` passed.
