# M5b+ Advanced AIR compute lowering

AIR 2.8 from Apple's offline MSL compiler now reaches Mesa NIR and NAK for
structured compute loops, branch merges, shared and private arrays, vector
arithmetic, and common math intrinsics.

## Lowering

- AIR basic blocks are emitted as an unstructured NIR CFG. Each phi source is
  attached to its predecessor once all SSA definitions exist, including values
  defined on a backedge. Mesa's `nir_lower_goto_ifs` lowers phi edge copies,
  reconstructs structured ifs and loops, and promotes the copies back to SSA.
  The bridge validates the unstructured CFG, the structured result, and the
  NIR passed to NAK.
- AIR address spaces 1 and 2 use 64-bit device addresses. Address space 3 uses
  aligned byte offsets and NIR shared load/store intrinsics. The bridge counts
  referenced static threadgroup globals and configured dynamic allocations in
  `nir->info.shared_size`, which NAK returns as `smem_bytes`. Array and vector
  GEPs use AIR allocation strides, including 16-byte storage for `float3`.
- Fixed-size entry-block `alloca` uses per-thread NIR scratch load/store
  intrinsics. The compiler returns NAK's private byte count separately from
  shared memory. LLVM lifetime markers are treated as optimization hints.
- Vector constants retain their lane bits. Extraction and insertion accept
  SSA indices and shuffles use the encoded constant mask. Aligned four-lane
  loads and stores reach NAK as 128-bit memory operations.
- AIR fast sin, cos, sqrt and rsqrt, fma, abs, min, max, clamp and dot map to
  NIR ALU operations. Integer min, max and clamp use the signedness in the AIR
  intrinsic's name. Grid position, workgroup position, local position, local
  index and workgroup size use NIR system values or the fixed compile size.

The existing compiler function and structs keep their C ABI. The additive
`nvd_air_compile_compute_sm75_with_memory` entry point takes byte lengths
indexed by `[[threadgroup(N)]]` and reports scratch bytes per thread. Callers
provide the scratch-size output for shaders that require it. Dynamic
threadgroup sizes are dispatch inputs in Metal. AIR's
`air.arg_type_size` describes one element. The CLI accepts repeated
`--threadgroup-bytes=INDEX:SIZE` arguments.

## Offline verification

```sh
CARGO_TARGET_DIR=$HOME/nvd-build/air cargo test --manifest-path userspace/air/Cargo.toml
bash tools/test-air-pipeline.sh
```

Five Rust tests passed. The pipeline compiled 12 real MSL kernels with the
local `NVDMetal.bundle` under Seatbelt `(deny iokit-open)`. The AIR compiler
linked assertion-enabled Mesa 26.3.1 (`debugoptimized`, `b_ndebug=if-release`),
validated NIR and produced SM 75 SASS for all 12. The pipeline also confirmed
that a missing `[[threadgroup(2)]]` length produces an error.

| Kernel | AIR bytes | SASS bytes | Instructions | Shared bytes | Scratch bytes/thread | Verified NAK output |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `vec_add` | 3520 | 272 | 17 | 0 | 0 | `ld.global`, `fadd`, `st.global` |
| `saxpy` | 3680 | 320 | 20 | 0 | 0 | `ffma` |
| `int_cond` | 3696 | 320 | 20 | 0 | 0 | `isetp.lt.u32`, `imad` |
| `barrier_vec3` | 3488 | 272 | 17 | 0 | 0 | `bar.sync`, `i2f.f32.u32` |
| `reduce_sum` | 4192 | 1760 | 110 | 256 | 0 | `ld.shared`, `st.shared`, `bar.sync` |
| `vec4_madd` | 3664 | 368 | 23 | 0 | 0 | `ld.global.a64.strong.gpu.b128`, `ffma`, `st.global.a64.strong.gpu.b128` |
| `math_trig` | 3856 | 320 | 20 | 0 | 0 | `mufu.sin`, `mufu.cos`, `mufu.sqrt`, `ffma`, `fmnmx` |
| `flow_phi` | 3872 | 1456 | 91 | 0 | 0 | `bra` with a NIR loop and loop-carried phis |
| `threadgroup_args` | 4000 | 496 | 31 | 1296 | 0 | `ld.shared`, `st.shared`, `bar.sync` |
| `vector_ops` | 3648 | 688 | 43 | 0 | 0 | `imnmx.i32`, 128-bit store |
| `local_array` | 3792 | 736 | 46 | 0 | 32 | `ld.local`, `st.local` |
| `math_vectors` | 4592 | 896 | 56 | 0 | 0 | `mufu.rsq`, `fmnmx`, signed and unsigned `imnmx` |

`threadgroup_args` reserves 260 bytes at index 0, 12 bytes of padding, and
1024 bytes at index 2. NAK puts the second allocation at offset `0x110`.
`reduce_sum` contains an AIR loop and phi, and NAK unrolls it for the tested
fixed 64-thread workgroup. `flow_phi` retains a loop with a runtime count.

## Remaining scope

Texture and sampler operations, atomics, struct fields, dynamic private
allocations, general function calls, and vertex and fragment entry points
remain unsupported. Wiring the Metal dispatch API to provide dynamic
threadgroup lengths and configure per-thread scratch is a separate
integration step. Live GPU execution remains unverified.
