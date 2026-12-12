# Milestone M0: Rust-to-XNU Kext Toolchain & Bring-Up Shell

Milestone M0 establishes the clean-room build pipeline that compiles `#![no_std]`
Rust from `core/` (`nv-core` + `nv-core-abi`) through the XNU platform crate
(`kernel/nv-xnu`) and links it into an x86_64 macOS IOKit kernel extension
(`NVDCore.kext`), verified statically without loading on the live system.

## 1. Host & Toolchain Setup

Host machine: macOS 26.7.3 (`Darwin 25.6.0`, x86_64), Xcode 26.5 (`Apple clang
21.0.0`, `MacOSX.sdk` 26.5). Heavy build outputs are placed on APFS at
`NVD_BUILD=$HOME/nvd-build` because `/Volumes/Data` is exFAT.

Toolchains installed in `$HOME/.rustup` (no `sudo`):

```sh
export PATH="$HOME/.cargo/bin:$PATH"
rustup toolchain install 1.100.0 --profile minimal \
  --component rustfmt,clippy \
  --target x86_64-unknown-linux-gnu,x86_64-pc-windows-msvc,x86_64-unknown-none
rustup default 1.100.0
rustup toolchain install nightly --profile minimal --component rust-src
```

Installed versions:
- `rustup 1.29.3 (edbc831ce 2026-11-02)`
- Default (matching `core/rust-toolchain.toml`): `rustc 1.100.0 (0ef1bc386 2026-11-09)`
- Kernel nightly (for `-Z build-std=core,alloc` + `-Z json-target-spec`): `rustc 1.102.0-nightly (0d885462f 2026-12-07)` with `rust-src`

### `core/` Offline Test Suite

Command:

```sh
cd core && CARGO_TARGET_DIR="$HOME/nvd-build/core" cargo test --workspace
```

Result: **PASS** — **1,879 passed, 0 failed, 154 ignored** (154 ignored oracle tests require the upstream Linux `nvdriver` checkout):
- `nv-core` unit tests: 1,867 passed, 0 failed, 154 ignored
- `tests/fecs_mailbox.rs`: 4 passed
- `tests/gr_load.rs`: 2 passed
- `tests/recorded_trace.rs`: 2 passed
- `tests/software_control_replay.rs`: 1 passed
- `tests/transport_replay.rs`: 1 passed
- `nv-core-abi` unit tests: 2 passed

## 2. Deliverables Built

- `kernel/targets/x86_64-apple-kernel.json` & `kernel/targets/README.md`:
  Custom Mach-O x86_64 kernel target derived from `x86_64-apple-darwin` and
  cross-checked against `clang++ -arch x86_64 -mkernel -fapple-kext`. Key
  settings: `disable-redzone: true`,
  `features: "-mmx,-sse,-sse2,-sse3,-ssse3,-sse4.1,-sse4.2,-avx,-avx2,+soft-float"`,
  `rustc-abi: "softfloat"`, `panic-strategy: "abort"`, `code-model: "small"`,
  `relocation-model: "static"`, `frame-pointer: "always"`, `no-builtins: true`,
  `has-thread-local: false`, `stack-probes: { "kind": "inline" }`.
- `kernel/nv-xnu/`:
  `#![no_std]` `staticlib` (`libnv_xnu.a`) depending on `../../core/nv-core` and
  `../../core/nv-core-abi`.
  - `src/allocator.rs`: `#[global_allocator]` backed by `nvd_xnu_alloc_zero` /
    `nvd_xnu_free` C shims.
  - `src/panic.rs`: `#[panic_handler]` formatting into a fixed 256-byte stack
    buffer and calling `nvd_xnu_panic`.
  - `src/lib.rs` & `include/nvd_rust.h`: exports `extern "C" fn nvd_rust_init`,
    which invokes `nv_core::hardware::pci_admitted`, `nv_core::hardware::product`,
    and `nv_core::gpu::chip_arch::profile_for` (plus `alloc::string::String` to
    format a log line through `nvd_xnu_log`), forcing the linker to pull real
    `nv-core` and `alloc` code into the kext.
  - All `unsafe` blocks are confined to `kernel/nv-xnu` with `// SAFETY:` comments.
- `kernel/kext/NVDCore/`:
  Minimal IOKit C++ shell (`NVDCore : public IOService`).
  - `Info.plist`: `org.nvdriver.NVDCore`, matches `IOPCIDevice` with
    `IOPCIPrimaryMatch = 0x1f0810de` (RTX 2060 TU106) and deliberately low
    `IOProbeScore = 100`. Minimal `OSBundleLibraries`:
    `com.apple.iokit.IOPCIFamily` (2.9), `com.apple.kpi.iokit` (25.6.0),
    `com.apple.kpi.libkern` (25.6.0).
  - `NVDCore.cpp`: checks `PE_parse_boot_argn("-nvdoff", ...)` in both `probe()`
    and `start()` so `-nvdoff` fails immediately; reads PCI config IDs
    (read-only, no BAR mapping in M0), calls `nvd_rust_init`, and `IOLog`s the
    result.
  - `NVDRustShims.cpp`: implements `nvd_xnu_alloc_zero` (`IOMallocZero` for
    `align <= 1`, `IOMallocAligned` + `bzero` for `align > 1`), `nvd_xnu_free`
    (`IOFree` / `IOFreeAligned`), `nvd_xnu_log` (`IOLog`), and `nvd_xnu_panic`
    (`IOLog` + `panic`).
  - `NVDCore_info.c`: `KMOD_EXPLICIT_DECL(org.nvdriver.NVDCore, "0.1.0", _start, _stop)`.
- `tools/build-kext.sh`:
  Builds `libnv_xnu.a`, compiles C/C++ with `-arch x86_64 -mkernel -fapple-kext`,
  links into `$HOME/nvd-build/NVDCore.kext` (`-nostdlib -Xlinker -kext -Xlinker -dead_strip -lkmod -lkmodc++ libclang_rt.cc_kext.a`), and supports `--verify`
  for automated static checks.

## 3. Build & Static Verification Results

Command:

```sh
bash tools/build-kext.sh --verify
```

Observed output summary (zero compiler warnings, zero linker warnings, exit 0):
- Output binary: `$HOME/nvd-build/NVDCore.kext/Contents/MacOS/NVDCore` —
  `Mach-O 64-bit kext bundle x86_64` (~1.5 MB).
- `plutil -lint "$HOME/nvd-build/NVDCore.kext/Contents/Info.plist"`: `OK`.
- `kmutil libraries -p "$HOME/nvd-build/NVDCore.kext" --all-symbols` diffed
  against `nm -u`: **304 / 304 undefined symbols resolved** (0 unresolved).
- `kmutil libraries -p "$HOME/nvd-build/NVDCore.kext" --xml`: requires only
  `com.apple.iokit.IOPCIFamily` (`2.9`), `com.apple.kpi.iokit` (`25.6.0`), and
  `com.apple.kpi.libkern` (`25.6.0`).
- `nm -m`: all non-vtable undefined symbols are XNU KPI symbols (`_IOFree`,
  `_IOFreeAligned`, `_IOLog`, `_IOMallocAligned`, `_IOMallocZero`,
  `_PE_parse_boot_argn`, `IOPCIDevice::extendedConfigRead16/32`,
  `IOPCIDevice::metaClass`, `OSMetaClassBase`/`IOService` runtime, `___bzero`,
  `___stack_chk_fail`, `___stack_chk_guard`, `_memcmp`, `_memcpy`, `_memmove`,
  `_memset`, `_panic`, `_strlen`).
- Defined symbols verified in linked `NVDCore`: `_kmod_info`, `__start`,
  `__stop`, `__ZN7NVDCore10gMetaClassE`, `_nvd_rust_init`, `_nvd_xnu_*`, and
  `nv_core` functions (`nv_core::hardware::pci_admitted`,
  `nv_core::hardware::product`, `nv_core::gpu::chip_arch::profile_for`).
- `otool -tV` static codegen audit:
  - `libnv_xnu.a`: `xmm/ymm/zmm = 0`, `mmx = 0`, red-zone `-(%rsp) = 0`.
  - Linked `NVDCore`: `xmm/ymm/zmm = 0`, `mmx = 0`, red-zone `-(%rsp) = 0`.
  - `_nvd_rust_init` prologue verified: `pushq %rbp; movq %rsp, %rbp; ...; subq $0x148, %rsp`.
- `otool -l`: no `__LLVM,__bitcode` section and no `__thread_vars` TLV section.

## 4. Key Findings & Open Issues

1. **Nightly requires `-Z json-target-spec`**: Rust 1.102-nightly rejects `.json`
   custom targets unless `-Z json-target-spec` is passed to `cargo`.
2. **LLVM version skew (Rust LLVM 23 vs Xcode Apple LLVM 21)**: With Cargo
   `lto = true`, Rust embeds LLVM 23 bitcode into non-LTO archive members
   (`compiler_builtins`), causing Xcode's LLVM 21 `nm` to fail with
   `Unknown attribute kind (105)`. M0 avoids this by setting `lto = false` with
   `RUSTFLAGS="-C embed-bitcode=no"` and `-Xlinker -dead_strip`. Tradeoff:
   unreferenced `pub` symbols in `nv-core` remain in the ~1.5 MB kext binary
   because Mach-O `ld -kext` keeps external symbols unless LTO internalizes them.
   If binary size matters in M1+, we can evaluate stripping `__LLVM,__bitcode`
   from `compiler_builtins` or enabling `lto = "fat"` once verified with Apple `ld`.
3. **`no-builtins: true` is mandatory for Mach-O kexts**: Without it, LLVM's
   `LoopIdiomRecognize` on `x86_64-apple-macosx` lowered an array fill in
   `nv-core` to user-space `_memset_pattern16`, which is absent from XNU KPIs.
   Adding `"no-builtins": true` (matching clang `-mkernel`'s `-fno-builtin`)
   eliminated `_memset_pattern16` completely.
4. **Dead-stripping `compiler_builtins`**: Without `-Xlinker -dead_strip`,
   linking pulled in unused `compiler_builtins` float helpers referencing `_fma`
   (adding a spurious `com.apple.kec.Libm` dependency). `-Xlinker -dead_strip`
   eliminated `_fma` while preserving `_kmod_info`, `__mod_init_func`, and
   `NVDCore::gMetaClass`.
5. **Memory intrinsics (`memcpy`/`memset`/`memmove`/`memcmp`/`bzero`/`strlen`)**:
   All six are exported by `com.apple.kpi.libkern (25.6.0)` and resolved cleanly
   by `kmutil libraries`. `nv-core` itself uses explicit loops for its own code;
   `core`/`alloc` and C++ shims use `libkern`'s KPI implementations.
6. **Floats & atomics in `nv-core`**: Non-test `nv-core` / `nv-core-abi` code
   contains zero `f32`/`f64` types and uses `AtomicBool`, `AtomicU32`, and
   `AtomicU64`, all natively lock-free on `penryn` (`max-atomic-width: 128`).
7. **Not loaded / runtime unverified**: Per hardware-safety rules (the RTX 2060
   is the machine's only display GPU), `NVDCore.kext` was **not** loaded,
   installed, or tested in a live kernel. Runtime validation (`-nvdoff`,
   IOKit matching, `nvd_rust_init`, allocator/panic paths) belongs to M1 on a
   safe test setup (separate APFS dev volume or secondary display GPU).
8. **SDK deprecation & nightly warning**: macOS 26 SDK marks `IOPCIDevice`
   `__kpi_deprecated("Use PCIDriverKit")` (suppressed with
   `-Wno-deprecated-declarations`; still linked against `IOPCIFamily 2.9`).
   Nightly `1.102.0-nightly (2026-12-07)` also emits a benign future-incompat
   warning in upstream `core v0.0.0`.
