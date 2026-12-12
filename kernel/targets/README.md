# `x86_64-apple-kernel.json`

Custom Rust target specification for building `#![no_std]` Rust static libraries
(`nv-core` + `nv-xnu`) as Mach-O relocatable objects suitable for linking into
x86_64 macOS XNU kernel extensions (`MH_KEXT_BUNDLE`).

## Derivation

Started from the built-in Darwin target spec printed by:

```sh
rustc +nightly -Z unstable-options --print target-spec-json --target x86_64-apple-darwin
```

and cross-checked against the exact LLVM cc1 flags and IR attributes emitted by
Apple Clang (Xcode 26.5 / Apple clang 21.0.0) when compiling C++ kext code with:

```sh
clang++ -arch x86_64 -mkernel -fapple-kext -isysroot "$(xcrun --show-sdk-path)" -### -c -x c++ /dev/null -o /dev/null
```

Observed clang `-mkernel -fapple-kext` cc1 flags:
- `-triple x86_64-apple-macosx26.0.0`
- `-target-cpu penryn`
- `-mrelocation-model static`
- `-mframe-pointer=all`
- `-disable-red-zone`
- `-no-implicit-float`
- `-ffreestanding`, `-fno-builtin`, `-fno-rtti`, `-fno-use-cxa-atexit`
- Default small code model (RIP-relative addressing, verified via `otool -tV` / `otool -r`)

## Field-by-field justification

| Field | Value | Reason / Comparison with `clang -mkernel -fapple-kext` |
|---|---|---|
| `arch` | `"x86_64"` | Target CPU architecture (Intel/Hackintosh x86_64 macOS). |
| `vendor` | `"apple"` | Apple ABI/object conventions. |
| `os` | `"macos"` | Required when `is-like-darwin: true` / `vendor: "apple"` so `rustc` computes the macOS deployment target (`MACOSX_DEPLOYMENT_TARGET` -> Mach-O `LC_BUILD_VERSION`) rather than panicking in `OSVersion::minimum_deployment_target`. `target-family` is intentionally omitted (no `"unix"` family) and `std` is not built (`-Z build-std=core,alloc`). |
| `llvm-target` | `"x86_64-apple-macosx"` | Instructs LLVM to emit x86_64 Mach-O objects with Darwin symbol underscore prefixing (`_foo`), `__TEXT,__text` / `__DATA,__data` sections, and `LC_BUILD_VERSION` compatible with `ld -kext`. |
| `binary-format` | `"mach-o"` | Mach-O relocatable `.o` objects inside static archives (`.a`) for Apple `ld`. |
| `archive-format` | `"darwin"` | BSD/Darwin `ar` archive format with `__.SYMDEF` symbol table expected by Apple `ld`. |
| `is-like-darwin` | `true` | Enables Darwin-specific rustc/Mach-O conventions (leading underscore mangling, Mach-O section naming). |
| `data-layout` | `"e-m:o-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128"` | Identical to both `x86_64-apple-darwin` and LLVM IR emitted by `clang++ -arch x86_64 -mkernel -fapple-kext`. |
| `target-pointer-width` | `64` | 64-bit LP64 kernel pointers. |
| `abi-return-struct-as-int` | `true` | Inherited from `x86_64-apple-darwin` so `extern "C"` struct returns match clang's x86_64 Darwin C ABI. |
| `cpu` | `"penryn"` | Matches clang `-mkernel`'s `-target-cpu penryn` (baseline x86_64 macOS CPU, includes `cmpxchg16b` / `+cx16`). |
| `features` | `"-mmx,-sse,-sse2,-sse3,-ssse3,-sse4.1,-sse4.2,-avx,-avx2,+soft-float"` | Stricter than clang's `-no-implicit-float`: disables all MMX/SSE/AVX vector/FP registers at the ISA feature level so neither `nv-core`, `nv-xnu`, nor `-Zbuild-std=core,alloc` can emit `xmm`/`ymm`/`mm` register uses that would corrupt user-space FPU/SSE state in XNU ring-0 context. |
| `rustc-abi` | `"softfloat"` | Required by rustc (and matching `x86_64-unknown-none`) whenever `+soft-float` is enabled on x86_64 so Rust's ABI layer does not attempt to pass floats in XMM registers. |
| `disable-redzone` | `true` | Matches clang `-disable-red-zone` (`noredzone`). Hardware interrupts/traps in ring 0 push the exception frame directly below `%rsp` and would clobber the 128-byte SysV red zone. |
| `frame-pointer` | `"always"` | Matches clang `-mframe-pointer=all`. XNU kernel backtraces (`paniclog`, LLDB, DTrace) walk `%rbp` frame chains. |
| `code-model` | `"small"` | Matches clang `-mkernel` (verified via `otool -tV` / `otool -r`: RIP-relative `X86_64_RELOC_SIGNED` / `X86_64_RELOC_BRANCH`). ELF's `"kernel"` code model assumes 32-bit sign-extended absolute addresses in `[-2 GiB, 0)`, which is invalid for XNU kexts placed in the kext virtual map (e.g. `0xffffff7f80000000`). |
| `relocation-model` | `"static"` | Matches clang `-mkernel`'s `-mrelocation-model static`. |
| `plt-by-default` | `false` | Direct calls; Mach-O kexts have no ELF PLT. |
| `panic-strategy` | `"abort"` | Matches clang `-mkernel` (`-fno-exceptions`). XNU has no unwinder (`libunwind` / `_Unwind_*`). |
| `eh-frame-header` | `false` | No `.eh_frame_hdr` unwind tables in kexts. |
| `stack-probes` | `{ "kind": "inline" }` | Emits inline page-probing loops for stack frames > 4 KiB without referencing any external runtime symbol (`___rust_probestack` or `___chkstk_darwin`), while protecting XNU's 16 KiB kernel stack guard page. |
| `has-thread-local` | `false` | XNU kexts do not support Mach-O TLV (`__thread_vars` / `_tlv_bootstrap`). |
| `dynamic-linking` | `false` | Kexts are statically linked `MH_KEXT_BUNDLE` relocatables, not dyld dylibs. |
| `has-rpath` | `false` | No dyld rpaths in kernel extensions. |
| `function-sections` | `false` | Inherited from `x86_64-apple-darwin` (Mach-O uses subsections-via-symbols rather than ELF per-function sections). |
| `max-atomic-width` | `128` | Matches `x86_64-apple-darwin` and `penryn` (`+cx16`); native lock-free atomics up to 128 bits (`nv-core` uses `AtomicBool`, `AtomicU32`, `AtomicU64`). |
| `no-builtins` | `true` | Matches clang `-mkernel`'s `-fno-builtin` (LLVM `"no-builtins"` attribute). Prevents LLVM's `LoopIdiomRecognize` / `TargetLibraryInfo` from synthesizing Darwin user-space libc calls (such as `_memset_pattern16`) that do not exist in XNU kernel KPIs. |
| `crt-objects-fallback` | `"false"` | No user-space CRT startup objects. |
| `linker-flavor` / `linker-is-gnu` / `lld-flavor` | `"darwin-cc"` / `false` / `"darwin"` | Standard Darwin toolchain metadata (actual final kext linking is driven by `clang++ -Xlinker -kext` in `tools/build-kext.sh`). |
| `debuginfo-kind` / `split-debuginfo` / `emit-debug-gdb-scripts` | `"dwarf-dsym"` / `"off"` / `false` | Keeps DWARF debug info compatible with Darwin tools (`dsymutil`) without invoking user-space `dsymutil` splitting during `staticlib` builds or emitting ELF `.debug_gdb_scripts`. |
