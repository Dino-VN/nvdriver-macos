# M5b: Clean-Room AIR Bitcode Reader & Direct AIR -> NIR -> NAK -> SM 75 SASS Pipeline

Milestone M5b implements a zero-LLVM-dependency, clean-room LLVM Bitstream &
Apple AIR bitcode parser in Rust (`userspace/air/`, crate `nvd-air`) with a
C FFI header (`userspace/air/include/nvd_air.h`), and a C lowering bridge + CLI
(`userspace/air/bridge/nvd_air2sass.c`) linked against Mesa 26.3.1 NIR + NAK
(`$HOME/nvd-build/mesa`) that compiles real Metal Shading Language (MSL) compute
kernels end-to-end into Turing SM 75 (RTX 2060 / TU106) SASS completely offline
under Seatbelt `(deny iokit-open)`.

## 1. Observed AIR Bitcode Structure (macOS 26.7 / GPUCompiler 32023)

Captured directly from `NVDMetal.bundle`'s offline `newLibraryWithSource:` path
(`GPUCompiler.framework/Versions/32023`, `metalfe-32023.886.1`):

- **Container wrapper:** 20-byte Apple/LLVM Darwin bitcode wrapper starting with
  `0x0B17C0DE` (LE), `version = 0`, `offset = 20`, `size`, `cputype = 0xFFFFFFFF`,
  wrapping a standard LLVM bitstream (`'B','C',0xC0,0xDE`).
- **Target & version:**
  - `MODULE_CODE_VERSION = 2` (relative SSA value IDs enabled, symbol names in
    top-level `STRTAB_BLOCK` id 23).
  - Target triple: `air64_v28-apple-macosx26.7.0`.
  - `!air.version = !{!{i32 2, i32 8, i32 0}}` (AIR 2.8.0).
- **Type system (`TYPE_BLOCK_ID_NEW`, id 17):**
  - Uses **typed pointers** (`TYPE_CODE_POINTER`, record 8: `[pointee_ty, addrspace]`),
    not opaque pointers.
  - Metal address spaces: `addrspace(1)` = `device`, `addrspace(2)` = `constant`,
    `addrspace(3)` = `threadgroup`.
  - Vector types (`TYPE_CODE_VECTOR`, record 12) used for `uint3` system values
    (e.g. `<3 x i32>`).
- **Metadata (`METADATA_BLOCK`, id 15):**
  - Uses modern `METADATA_STRINGS` (record 35) with VBR-6 bit-packed string
    lengths followed by concatenated UTF-8 bytes in a blob.
  - Entry points are listed in named metadata `!air.kernel = !{!k0, ...}`, where
    each `!k` is `!{func_value_md, attrs_md, arg_list_md}`.
  - Each buffer argument tuple carries:
    `!{arg_idx, !"air.buffer", !"air.location_index", i32 N, ..., !"air.read" | !"air.read_write", !"air.address_space", i32 AS, !"air.arg_type_size", i32 SZ, ..., !"air.arg_type_name", !"T", !"air.arg_name", !"name"}`.
  - System value arguments carry tags such as `!"air.thread_position_in_grid"`.
- **Intrinsics (`STRTAB` + `FUNC_CODE_INST_CALL`, record 34):**
  - `ccinfo` bit 15 (`0x8000`) indicates an explicit function type operand; bit 17
    (`0x20000`) indicates a preceding fast-math flags operand.
  - Observed AIR intrinsics: `@air.wg.barrier(i32, i32)` for
    `threadgroup_barrier(...)`, `@air.convert.f.f32.u.i32(i32)` for `float(uint)`.

## 2. Architecture & Supported IR Subset

- **`userspace/air/` (`nvd-air` Rust crate):**
  - `src/bitstream.rs`, `src/ir.rs`, `src/parser.rs`: `#![forbid(unsafe_code)]`.
    Decodes Darwin wrapper, LLVM bitstream blocks (`BLOCKINFO`, `MODULE`,
    `TYPE_NEW`, `CONSTANTS`, `METADATA`, `FUNCTION`, `VALUE_SYMTAB`, `STRTAB`),
    abbreviations (`Literal`, `Fixed`, `VBR`, `Char6`, `Array`, `Blob`), signed
    VBR constants, relative SSA value IDs, and `!air.kernel` metadata.
  - `src/ffi.rs` + `include/nvd_air.h`: Thin C ABI (`nvd_air_parse`,
    `nvd_air_dump_ir`, `nvd_air_free`, kernel/arg/value/block/instruction
    accessors). All `unsafe` is confined to `ffi.rs` with `// SAFETY:` comments.
- **`userspace/air/bridge/` (`nvd-air2sass`):**
  - `nvd_air2sass.c` + `build.sh`: Links `libnvd_air.a` with Mesa 26.3.1
    `libnir.a`, `libnak.a`, `libnak_rs.a`, `libnil.a`, and `libmesa_util.a`
    into `$HOME/nvd-build/air/nvd-air2sass`.
  - Maps Metal `[[buffer(N)]]` to constant buffer 0 offset `8*N` (64-bit GPU VA,
    matching `nvd-shaderc`) via `nir_ldc_nv` + `nir_pack_64_2x32`.
  - Maps `[[thread_position_in_grid]]` (scalar `uint` or `uint3`) to
    `nir_load_global_invocation_id`, plus `thread_position_in_threadgroup`,
    `threadgroup_position_in_grid`, `threads_per_threadgroup`, and
    `thread_index_in_threadgroup`.
  - Supported IR instructions: integer & float `binop` (`add/sub/mul/div/rem/shl/lshr/ashr/and/or/xor`, `fadd/fsub/fmul/fdiv/frem`),
    `cast` (`zext/sext/trunc/uitofp/sitofp/fptoui/fptosi/fpext/fptrunc/bitcast`),
    `getelementptr`, `load`, `store`, `icmp`, `fcmp`, `select`, `extractelement`,
    structured `br` (`if-then`, `if-then-else`, early exit), `ret`, and AIR
    intrinsics (`air.wg.barrier`, `air.convert.*`, `fma`).
  - Validates NIR (`nir_validate_shader` before and after NAK preprocessing)
    and compiles via `nak_compile_shader` for SM 75.

## 3. Verification Commands & Results

Ran `bash tools/test-air-pipeline.sh` (which builds `nvd-msl2air`, compiles 4
real MSL kernels via `NVDMetal.bundle` under `(deny iokit-open)`, runs
`CARGO_TARGET_DIR=$HOME/nvd-build/air cargo test`, builds `nvd-air2sass`, and
verifies all 4 `.air` -> `.sass` compilations):

- **Rust unit tests (`cargo test`):** 5 passed, 0 failed, 0 warnings.
- **End-to-end MSL -> AIR -> NIR -> NAK -> SM 75 SASS results:**

| Kernel | AIR bytes | SM 75 SASS bytes | Instructions | GPRs | Barriers | Key NAK instructions verified |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `vec_add` | 3520 | 272 | 17 | 24 | 0 | `ld.global.a64`, `fadd.ftz`, `st.global.a64` |
| `saxpy` | 3680 | 320 | 20 | 24 | 0 | `ld.global.a64`, `ffma.ftz`, `st.global.a64` |
| `int_cond` | 3696 | 320 | 20 | 24 | 0 | `isetp.lt.u32`, `@!p0 exit`, `imad`, `ld.global.a64`, `st.global.a64` |
| `barrier_vec3` | 3488 | 272 | 17 | 24 | 1 | `bar.sync`, `i2f.f32.u32.re`, `membar.sc..cta`, `st.global.a64` |

Excerpt from `saxpy` (`out[gid] = a[gid] * scale + b[gid]`) NAK output:

```text
AIR kernel 'saxpy' (triple=air64_v28-apple-macosx26.7.0, args=5, blocks=1)
  arg[0] 'a' (float): [[buffer(0)]] addrspace=1 access=1
  arg[1] 'b' (float): [[buffer(1)]] addrspace=1 access=1
  arg[2] 'out' (float): [[buffer(2)]] addrspace=1 access=3
  arg[3] 'scale' (float): [[buffer(3)]] addrspace=2 access=1
  arg[4] 'gid' (uint): sysval kind=2
 r0  = ld.global.a64.strong.gpu.b32 [r2..4+ur0..2], pT
 r1  = ld.global.a64.strong.gpu.b32 [rZ+ur6..8], pT
 r4  = ld.global.a64.strong.gpu.b32 [r2..4+ur2..4], pT
 r0  = ffma.ftz r1 r0 r4
       st.global.a64.strong.gpu.b32 [r2..4+ur4..6] r0
sm_75, 320 bytes, 20 instructions, 24 GPRs, workgroup 64x1x1, 0 B shared, 0 control barriers
```

*(Note: GPU execution of the emitted SM 75 SASS on the RTX 2060 hardware is not
yet wired and remains unverified until M5c integrates `nvd-air` + NAK into
`NVDMetal.bundle`'s live RMAPI backend.)*

## 4. Remaining AIR Features for Real Metal Shaders

1. **General CFG structurization & `phi` nodes:** Loops (`for`/`while`),
   multi-exit branches, and SSA `phi` lowering into NIR loops / variables.
2. **Threadgroup (`addrspace(3)`) memory & `alloca`:** Lowering `addrspace(3)`
   globals/arguments to `nir_var_mem_shared` and stack `alloca` to
   `nir_var_function_temp`.
3. **Struct & multi-index GEP / vector loads & stores:** `float4`/`uint4`,
   `shufflevector`, `insertelement`, `extractvalue`/`insertvalue`, struct field
   offset computation via data layout.
4. **AIR math, atomic, and texture/sampler intrinsics:** `air.fast_*` math
   (`sin/cos/sqrt/rsqrt/exp2/log2`), `air.atomic.*`, and texture/sampler
   intrinsics (`air.sample_texture_2d`, `air.read_texture_2d`,
   `air.write_texture_2d`) mapped to Turing bindless `nil` descriptors.
5. **Graphics stages & dynamic workgroup size:** `!air.vertex` / `!air.fragment`
   metadata, stage inputs/outputs, and passing runtime `workgroup_size` via
   constant buffer 0 instead of fixed `64x1x1`.
