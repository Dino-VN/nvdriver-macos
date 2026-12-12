# nvdriver-macos: rules for every agent

These rules apply to every agent and subagent working in this repository. Copy them into any brief you give a helper.

## What this project is

A clean-room, open-source (MIT) NVIDIA GPU driver for Intel/Hackintosh macOS (Tahoe 26, x86_64), built on
[nvdriver-core](https://github.com/nvdriver/nvdriver-core) (submodule at `core/`). First target: **GeForce RTX 2060,
TU106, PCI 10de:1f08** (the GPU in the development machine). Priorities: kernel core → display → **native Metal**.
Later: OpenGL, OpenCL, video encode/decode, Vulkan, CUDA. See [docs/PLAN.md](docs/PLAN.md).

## 1. Sources

- Allowed bases: the `nvdriver` GitHub organisation (nvdriver, nvdriver-core, nvdriver-windows, nvdriver-firmware;
  read-only clones in `reference/`), Mesa (NVK, NAK, nil, nv_push headers; MIT), Apple public SDK/KDK headers,
  Apple open source (XNU, IOKit), public documentation.
- Inspecting Apple's own system binaries (Metal.framework, IOAcceleratorFamily2, vendor MTL/GL driver bundles shipped
  in `/System`) to learn interfaces is allowed. Do not copy Apple code.
- **Do not use, read, or copy anything from the NullMoth / HighDelay macOS NVIDIA driver** (kexts `com.nullmoth.*`,
  `/Library/GPUBundles/NVMTLDriver.bundle`, `/Library/GPUBundles/nvmtl`, `/Volumes/Data/Projects/nvidia-macos-driver-nvk`).
  It is installed on this machine but it is not part of this project (different licence, and we build from scratch).
- `core/` is upstream nvdriver-core. Do not edit it in place for macOS-only reasons; macOS code lives in `kernel/`.
  Fixes that belong upstream go in a separate, clearly marked patch.

## 2. Hardware safety (the RTX 2060 is the only display adapter in this machine)

- **Never** `kextload`, `kmutil load`, install into `/Library/Extensions`, rebuild kernel collections, change NVRAM or
  boot-args, or open the GPU's PCI device from user space. Only the coordinator does that, with the user's approval.
- Never unload or disturb the currently loaded GPU kexts.
- Building, static checks (`kmutil libraries`, `nm`, `otool`), unit tests and offline/mock tests are always fine.
- No `sudo` unless the coordinator explicitly says so.

## 3. Build environment

- `/Volumes/Data` is **exFAT/FAT** (no symlinks, no Unix permissions, case-insensitive, slow). Keep sources here, but
  put heavy build output on APFS: `NVD_BUILD=$HOME/nvd-build` (Cargo `CARGO_TARGET_DIR`, Mesa/meson build dirs, kext
  bundles that need root:wheel ownership).
- Rust: rustup in the user's home, nightly with `rust-src` (kernel builds use `-Zbuild-std=core,alloc`).
- Xcode 26.5 / MacOSX SDK. No Homebrew; install tools into `$HOME` (pip --user, cargo install, prebuilt binaries).

## 4. Engineering rules

- Do not guess hardware register sequences, struct layouts or ABI. Take them from nvdriver/nvdriver-core, Mesa, or
  measurement; cite the source file in a comment.
- nv-core rules carry over: kernel Rust is `#![no_std]`; keep `unsafe` confined to the thin FFI layer in
  `kernel/nv-xnu`, with a `// SAFETY:` comment on every block.
- Every deliverable states how it was verified (command + result). Unverified claims are marked as such.
- Write findings to `docs/` as you go; keep docs short and factual.
