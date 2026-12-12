# M5e Design: Turing 3D (`NVC597`) Native Metal Graphics Pipeline

Design specification for bringing up native Metal 3D rendering (`vertex` +
`fragment`, color render targets, clear, viewport/scissor, draws, and 2D texture
sampling) on **Turing TU106 (`NVC597`, SM 75, RTX 2060)** in `NVDMetal.bundle`
on top of the existing M5b/M5c AIR compiler and M5d Turing pushbuffer
infrastructure.

All Mesa references below are verified against `$HOME/nvd-src/mesa` (Mesa
26.3.1), all AIR bitcode observations are measured offline on macOS 26.7
(GPUCompiler 32023.886) under Seatbelt `(deny iokit-open)`, and all Metal ABI
hooks are cross-referenced against [METAL-PLUGIN-ABI.md](file:///Volumes/Data/Projects/nvdriver-macos/docs/METAL-PLUGIN-ABI.md).
Any extrapolated behavior not yet executed in code is marked **[inference]**.

---

## 1. Apple AIR Vertex & Fragment Shader Metadata (Measured Offline)

### 1.1 Offline Probe Methodology

Using `$HOME/nvd-build/air-tests/nvd-msl2air` inside Seatbelt
(`sandbox-exec -p '(version 1) (allow default) (deny iokit-open)'`) against
`NVDMetal.bundle`, three MSL 4.0 test files (six shaders) were compiled to raw
Darwin-wrapped AIR bitcode in `$HOME/nvd-build/air-3d-probe/` and decoded with
a standalone bitcode dumper linked against `nvd_air::bitstream`:

- `tri_tex.metal` -> `vs_main.air` (4000 B), `fs_main.air` (4080 B):
  `VertexIn [[stage_in]]` (`[[attribute(0)]]` / `[[attribute(1)]]`),
  `VertexOut` (`[[position]]`, smooth `uv`, `color [[flat]]`), `[[vertex_id]]`,
  `[[instance_id]]`, `constant Uniforms& [[buffer(0)]]`, `texture2d<float> [[texture(0)]]`,
  `sampler [[sampler(0)]]`, `tex.sample(samp, in.uv)`.
- `extra_variants.metal` -> `vs_vid.air` (3072 B), `fs_mrt_depth.air` (3696 B):
  `[[vertex_id]]`-only VS, `[[center_no_perspective]]`, `[[color(0)]]`,
  `[[depth(any)]]`, `tex.sample(..., level(0.0f))`.
- `extra2.metal` -> `vs_user.air` (3104 B), `fs_user.air` (3984 B):
  `[[user(my_uv)]]`, `[[centroid_perspective]]`, `[[sample_perspective]]`,
  MRT `[[color(0)]]` + `[[color(1)]]`, `tex.sample(..., bias(1.0f))`,
  `tex.read(uint2(0, 0), 0)`.

Common module header across all six binaries (matching [M5B-AIR-TO-NIR.md](file:///Volumes/Data/Projects/nvdriver-macos/docs/M5B-AIR-TO-NIR.md)):

- `MODULE_CODE_VERSION = 2`, triple `air64_v28-apple-macosx26.7.0`.
- `!air.version = !{!{i32 2, i32 8, i32 0}}`, `!air.language_version = !{!"Metal", i32 4, i32 0, i32 0}`.
- `!air.compile_options` contains `!"air.compile.denorms_disable"`,
  `!"air.compile.fast_math_enable"`, `!"air.compile.framebuffer_fetch_enable"`.
- Resource limit module flags: `air.max_device_buffers = 31`,
  `air.max_constant_buffers = 31`, `air.max_threadgroup_buffers = 31`,
  `air.max_textures = 128`, `air.max_read_write_textures = 8`,
  `air.max_samplers = 16`.

### 1.2 New Bitcode Encodings Needed Beyond M5b Compute

Graphics shaders rely heavily on aggregates and vector swizzles not needed by the
M5b compute kernels:

| LLVM Bitcode Record | Purpose Observed in VS/FS | Notes |
| --- | --- | --- |
| `CST_CODE` `26` (empty ops `[]`) | Poison scalar/vector base for `insertelement` / `shufflevector` / `CST_CODE_AGGREGATE` | Apple LLVM emits record ID `26` (alongside `CST_CODE_UNDEF=3`, `CST_CODE_POISON=25`) as poison base operand (observed in `vs_main.air` and `vs_vid.air`). |
| `CST_CODE_AGGREGATE` (`7`) | Constant vectors/structs with poison/float elements | Observed `agg{%16, %16, 0.0f, 1.0f}` and full packed return structs `agg{...}`. |
| `FUNC_CODE_INST_SHUFFLEVEC` (`8`) | Splat/swizzle (`<2 x float>` -> `<4 x float>`) | Used for `float4(in.pos, 0, 1)` matrix multiply and `tint * scalar`. |
| `FUNC_CODE_INST_EXTRACTVAL` (`26`) | Extract `<4 x float>` color at `[0]` from `{ <4 x float>, i8 }` texture call result | Observed on every `air.sample_texture_2d` / `air.read_texture_2d`. |
| `FUNC_CODE_INST_INSERTVAL` (`27`) | Pack vertex/fragment return struct `<{ ... }>` | Populates fields `[0..N-1]` before `ret`. |

### 1.3 Observed `!air.vertex` Metadata & Function Signature

Entry tuple in named metadata `!air.vertex`:

```llvm
!air.vertex = !{!{ptr @vs_main, !outputs_list, !inputs_list}}
```

- **Function return type:** Packed struct `<{ <4 x float>, <2 x float>, <4 x float> }>`
  containing each `VertexOut` member in declaration order.
- **Outputs list (`!outputs_list`):** One metadata tuple per return struct field:
  - Position: `!{!"air.position", !"air.arg_type_name", !"float4", !"air.arg_name", !"position"}`
  - Varying without `[[user(...)]]`: `!{!"air.vertex_output", !"generated(2uvDv2_f)", !"air.arg_type_name", !"float2", !"air.arg_name", !"uv"}`
    (format: `generated(<ident_len><ident><Itanium_mangled_type>)`, e.g. `5colorDv4_f`).
  - Varying with `[[user(my_uv)]]`: `!{!"air.vertex_output", !"user(my_uv)", !"air.arg_type_name", !"float2", !"air.arg_name", !"uv"}`.
- **Inputs list (`!inputs_list`):** Each tuple starts with `i32 <fn_arg_index>`:
  - Flattened `[[stage_in]]` `[[attribute(N)]]`: each struct member becomes its own function parameter:
    `!{i32 0, !"air.vertex_input", !"air.location_index", i32 0, i32 1, !"air.arg_type_name", !"float2", !"air.arg_name", !"pos"}`
    (the trailing `i32 1` is location count / vector element count; **[inference]** matrix attributes occupy consecutive location indices with count > 1).
  - System values:
    - `!{i32 idx, !"air.vertex_id", !"air.arg_type_name", !"uint", !"air.arg_name", !"vid" [, !"air.arg_unused"]}`
    - `!{i32 idx, !"air.instance_id", !"air.arg_type_name", !"uint", !"air.arg_name", !"iid"}`
  - Buffers (`[[buffer(N)]]`, here `constant Uniforms& [[buffer(0)]]`):
    `!{i32 4, !"air.buffer", !"air.buffer_size", i32 80, !"air.location_index", i32 0, i32 1, !"air.read", !"air.address_space", i32 2, !"air.struct_type_info", !{...}, !"air.arg_type_size", i32 80, !"air.arg_type_align_size", i32 16, !"air.arg_type_name", !"Uniforms", !"air.arg_name", !"u"}`.

### 1.4 Observed `!air.fragment` Metadata & Function Signature

Entry tuple in named metadata `!air.fragment`:

```llvm
!air.fragment = !{!{ptr @fs_main, !outputs_list, !inputs_list}}
```

- **Function return type:** `<4 x float>` for a single render target, or packed
  struct `<{ <4 x float>, ... }>` for multiple render targets / depth export.
- **Outputs list (`!outputs_list`):**
  - Color target `N`:
    `!{!"air.render_target", i32 N, i32 0, !"air.arg_type_name", !"float4" [, !"air.arg_name", !"color0"]}`
    (0-based RT index `N` in `[[color(N)]]`; second `i32 0` observed across single and MRT `float4` targets — **[inference]** component/subpixel tag).
  - Depth export (`[[depth(any)]]`, and by analogy `greater`/`less`):
    `!{!"air.depth", !"air.depth_qualifier", !"air.any", !"air.arg_type_name", !"float", !"air.arg_name", !"depth"}`.
- **Inputs list (`!inputs_list`):** Each tuple starts with `i32 <fn_arg_index>`:
  - `[[position]]` (always parameter `0` when `[[stage_in]]` or explicit position is present):
    `!{i32 0, !"air.position", !"air.center", !"air.no_perspective", !"air.arg_type_name", !"float4", !"air.arg_name", !"position" [, !"air.arg_unused"]}`.
  - Stage-in varyings (`!"air.fragment_input"`): matched to vertex outputs by exact tag string (`!"generated(...)"` or `!"user(...)"`), followed by interpolation metadata:

| MSL Attribute | Observed `!air.fragment_input` Tags |
| --- | --- |
| *(default / smooth)* | `!"air.center"`, `!"air.perspective"` |
| `[[center_no_perspective]]` | `!"air.center"`, `!"air.no_perspective"` |
| `[[centroid_perspective]]` | `!"air.centroid"`, `!"air.perspective"` |
| `[[sample_perspective]]` | `!"air.sample"`, `!"air.perspective"` |
| `[[flat]]` | `!"air.flat"` *(single tag)* |

  - Textures (`[[texture(N)]]`): parameter type `opaque addrspace(1)*`:
    `!{i32 idx, !"air.texture", !"air.location_index", i32 N, i32 1, !"air.sample", !"air.arg_type_name", !"texture2d<float, sample>", !"air.arg_name", !"tex"}`
  - Samplers (`[[sampler(N)]]`): parameter type `opaque addrspace(2)*`:
    `!{i32 idx, !"air.sampler", !"air.location_index", i32 N, i32 1, !"air.arg_type_name", !"sampler", !"air.arg_name", !"samp"}`
  - Constant / device buffers (`[[buffer(N)]]`): identical `!"air.buffer"` schema as vertex/kernel.

### 1.5 Observed Texture Sampling & Read Intrinsics

All observed 2D texture operations return `{ <4 x float>, i8 }` (texels + sparse residency byte), immediately followed by `extractvalue %call, [0]`:

- **Sampled 2D (`tex.sample`):**
  ```llvm
  %res = call @air.sample_texture_2d.v4f32(
      opaque addrspace(1)* %tex,
      opaque addrspace(2)* %samp,
      <2 x float> %uv,
      i1 -1,                 ; is_normalized_coord? (observed -1 / true across all sample() probes)
      <2 x i32> <0, 0>,      ; int2 texel offset
      i1 %is_explicit_lod,   ; 0 = auto / bias; -1 (true) = level(lod)
      float %lod_or_bias,    ; 0.0 for default sample(); b for bias(b); l for level(l)
      float %min_lod_clamp,  ; 0.0 when omitted
      i32 0                  ; sampler/sparse mode flags [inference]
  ) -> { <4 x float>, i8 }
  ```
- **Integer texel read (`tex.read(uint2(x, y), lod)`):**
  ```llvm
  %rs = call @air.get_read_sampler() -> opaque addrspace(2)*
  %res = call @air.read_texture_2d.v4f32(
      opaque addrspace(1)* %tex,
      opaque addrspace(2)* %rs,
      <2 x i32> %coord,
      <2 x i32> <0, 0>,      ; offset [inference]
      i32 %mip_level,
      i32 0
  ) -> { <4 x float>, i8 }
  ```

---

## 2. AIR -> NIR -> NAK for Vertex & Fragment Stages on SM 75

Source basis: `$HOME/nvd-src/mesa/src/nouveau/compiler/` (`nak.h`, `nak_private.h`, `nak_nir.c`, `nak_nir_lower_vtg_io.c`, `nak_nir_lower_fs_inputs.c`, `nak_nir_lower_tex.c`, `nak/api.rs`, `nak/sph.rs`, `nak/from_nir.rs`).

### 2.1 Compilation Entry Point, Keys, and Pipeline State

1. Caller constructs `nir_shader` with stage `MESA_SHADER_VERTEX` or `MESA_SHADER_FRAGMENT`.
2. Call `nak_preprocess_nir(nir, nak)` (`nak_nir.c:373`), lower descriptors/CB0/IO (`nir->info.io_lowered = true`, matching `nvk_shader.c:493`), then compile:
   ```c
   struct nak_shader_bin *nak_compile_shader(
       nir_shader *nir, bool dump_asm, const struct nak_compiler *nak,
       nir_variable_mode robust2_modes, const struct nak_fs_key *fs_key,
       bool has_task_shader);
   ```
   (`nak.h:282`, `nak/api.rs:563`; `nak_compile_shader` runs `nak_postprocess_nir` at `nak_nir.c:1634` before translation in `from_nir.rs`).
3. **`struct nak_fs_key`** (`nak.h:54`):
   - `bool zs_self_dep;` (drives `kills_pixels` in SPH)
   - `bool force_sample_shading;` (forces per-sample interpolation)
   - `bool uses_underestimate;` (drives `uses_inner_coverage` in SPH)
4. **Vertex-Fragment Linking Note:** Unlike SPIR-V, AIR links VS outputs to FS inputs by metadata tag string (`!"generated(...)"` / `!"user(...)"`), not numeric `location`! During `MTLRenderPipelineState` creation (when VS + FS pair is known), our Metal bridge assigns contiguous `VARYING_SLOT_VAR0 + k` slots (`k = 0..`) across matching VS `air.vertex_output` <-> FS `air.fragment_input` pairs, skipping dead FS varyings or packing matched slots cleanly, then lowers both stages to SM 75 SASS/SPH.

### 2.2 Shader Program Header (SPH) on Turing (`sm == 75`)

- **Size & Version:** `SPHV4_SHADER_HEADER_SIZE = 32` dwords (**128 bytes**, `nak/sph.rs:20`, `nvk_shader.h:30`: `TU102_SHADER_HEADER_SIZE = 32 * 4`). For `sm >= 73`, `sph_version = 4`, `sass_version = 1` (`nak/sph.rs:119, 511`).
- Returned in `nak_shader_bin->info.hdr[32]` (`nak.h:221`), along with `info.num_gprs` (includes hardware reserved minimum of 4 GPRs, `nak/api.rs:277`), `info.slm_size`, `info.crs_size`, `info.num_instrs`, and stage-specific `info.fs` / `info.vtg` flags (`nak.h:158-206`).
- SPH type (`nak/sph.rs:113-117`): `SPHV3_T1_SPH_TYPE_TYPE_01_VTG` (`Vertex`) for VS and `SPHV3_T1_SPH_TYPE_TYPE_02_PS` (`Fragment`) for FS.

### 2.3 Vertex Stage (`MESA_SHADER_VERTEX`) I/O & Attribute Addressing

Defined in `nak_private.h:27-102` and lowered by `nak_nir_lower_vtg_io.c`:

- **Vertex inputs:** `VERT_ATTRIB_GENERIC0 + i` maps to attribute address `0x080 + i * 0x10` (`nak_attribute_attr_addr`, `nak_private.h:61-63`), read via `nir_ald_nv` (`OpALd`).
- **System values:**
  - `SYSTEM_VALUE_VERTEX_ID` / `VERTEX_ID_ZERO_BASE` -> `NAK_ATTR_VERTEX_ID = 0x2fc`
  - `SYSTEM_VALUE_INSTANCE_ID` -> `NAK_ATTR_INSTANCE_ID = 0x2f8`
- **Vertex outputs:**
  - `VARYING_SLOT_POS` (`[[position]]`) -> `0x070..0x07c` (`vec4`)
  - `VARYING_SLOT_VAR0 + k` -> `0x080 + k * 0x10`
  - Written via `nir_ast_nv` (`OpASt`).
- `nak_nir_lower_vtg_io` populates `attr_in` (`imap_g_vtg` in SPH), `attr_out` (`omap_g`), `sysvals_in`/`sysvals_out`, and `store_req_start`/`store_req_end` (`sph.rs:477-496`), plus `isbe_space_sharing_enable` (`sph.rs:561`).

### 2.4 Fragment Stage (`MESA_SHADER_FRAGMENT`) Inputs, Interpolation & Outputs

- **Inputs (`nak_nir_lower_fs_inputs.c`, `nak_nir.c:467-488`):**
  - `VARYING_SLOT_POS` (`[[position]]` in FS) -> `NAK_ATTR_FRAG_COORD = 0x070` (`x, y, z, 1/w` via screen-linear `ipa` / `PixelImap::ScreenLinear`).
  - `VARYING_SLOT_VAR0 + k` -> `0x080 + k * 0x10`, converted to `nir_ipa_nv` (`OpIpa`):
    - `[[flat]]` (`INTERP_MODE_FLAT`): `NAK_INTERP_MODE_CONSTANT`, `NAK_INTERP_FREQ_CONSTANT` -> `PixelImap::Constant` (`1`).
    - Smooth (`INTERP_MODE_SMOOTH`): `NAK_INTERP_MODE_PERSPECTIVE`, `NAK_INTERP_FREQ_PASS` -> `PixelImap::Perspective` (`2`). On SM 70+ (`nak_nir_lower_fs_inputs.c`), NAK follows `OpIpa` with `fmul_rtz(ipa_val, rcp(w))`, loading `w` from `0x7c` via `SCREEN_LINEAR`.
    - `[[center_no_perspective]]` (`INTERP_MODE_NOPERSPECTIVE`): `NAK_INTERP_MODE_SCREEN_LINEAR` -> `PixelImap::ScreenLinear` (`3`).
    - `[[centroid_perspective]]` -> `NAK_INTERP_LOC_CENTROID`; `[[sample_perspective]]` -> `INTERP_MODE_SAMPLE` / sets `nir->info.fs.uses_sample_shading`.
  - `nak_sph.rs` packs 2 bits per scalar component (`Unused=0, Constant=1, Perspective=2, ScreenLinear=3`) into `imap_g_ps` (`sph.rs:66-82, 532-534`).
- **Outputs (`nak_nir.c:815-844`, `nak/from_nir.rs:2995-3039`):**
  - `FRAG_RESULT_DATA0 + n` (`[[color(n)]]`) -> `NAK_FS_OUT_COLOR(n) = n * 0x10` (+ component byte offset `0, 4, 8, 12`).
  - `FRAG_RESULT_SAMPLE_MASK` -> `NAK_FS_OUT_SAMPLE_MASK = 0x80`.
  - `FRAG_RESULT_DEPTH` (`[[depth(...)]]`) -> `NAK_FS_OUT_DEPTH = 0x84`.
  - Lowered to per-scalar `nir_fs_out_nv` intrinsics followed by a single `nir_copy_fs_outputs_nv` (which lowers to `OpRegOut` placing color vec4s + optional sample_mask/depth in fixed ABI registers).
  - SPH fields (`sph.rs:545-567`): `multiple_render_target_enable = true` (explicit MRT outputs rather than RT0 broadcast), `omap_targets(io.writes_color)`, `omap_depth(io.writes_depth)`, `omap_sample_mask(io.writes_sample_mask)`, `kills_pixels(stage.uses_kill || fs_key.zs_self_dep)`.

### 2.5 Texture Sampling & Resource ABI in NIR -> NAK

Defined in `nak_nir_lower_tex.c:19-54, 190-231` and `nak/sm70_encode.rs:2892-3217`:

- SM 70+ has **no legacy bound textures** (`TexRef::Bound` panics at `sm70_encode.rs:2895`).
- Texture handles pack `(sampler_index << 20) | (image_index & 0xFFFFF)` (`nvk_descriptor_types.h:15-16, 42-45`):
  - **CBUF mode (`TexRef::CBuf`):** If NIR supplies `texture_handle` as `nir_ldc_nv(cb_idx, imm_offset)`, `nak_nir_lower_tex` encodes `NAK_NIR_TEX_REF_TYPE_CBUF` (`(cb_idx << 16) | offset`), emitting e.g. `TEX c[cb_idx][offset]` directly (`sm70_encode.rs:2897`).
  - **Bindless mode (`TexRef::Bindless`):** Otherwise `NAK_NIR_TEX_REF_TYPE_BINDLESS` emits `TEX.B` taking the packed 32-bit handle in a GPR (`sm70_encode.rs:2902-2909`).
- For M5e, **CB0** stays unified across compute and graphics:
  - Bytes `0..247`: `[[buffer(b)]]` 64-bit GPU VAs at `8 * b` (`b = 0..30`), matching M5b/M5c/M5d.
  - **[inference]** Bytes `256+`: packed 32-bit `(sampler_idx << 20) | tex_idx` words for Metal `[[texture(t)]]` / `[[sampler(s)]]` bindings (using `ldc_nv(0, 256 + ...)` or a small dedicated table so both combined and separate texture/sampler pairs work directly via `TexRef::CBuf` or `TexRef::Bindless`).

---

## 3. Turing 3D (`NVC597`) Minimal Render Pass Sequence

All method addresses, enums, and bitfields below are verified against `$HOME/nvd-src/mesa/src/nouveau/headers/nvidia/classes/clc597.h`, `nv_push.h`, `nvk_shader.c`, `nvk_cmd_draw.c`, `nvk_cmd_clear.c`, and `nvk_queue.c`.

### 3.1 Subchannel & Object Binding

- In Mesa `nv_push.h:75,81,94`, Nouveau places **3D (`0xC597`) on subchannel 0**, Compute (`0xC5C0`) on subchannel 1, and Copy (`0xC5B5`) on subchannel 4.
- In our `nvd_pushbuf.h:31-33`, `NVD_SUBCH_HOST = 0`, `NVD_SUBCH_COMPUTE = 1`, `NVD_SUBCH_COPY = 4`. Because host GPFIFO methods (`C46F`/`C56F` `SEM_*`, `WFI`) are strictly `< 0x0100`, NVK/host and `NVC597` (`SET_OBJECT` at `0x0000`, all 3D state methods `>= 0x0100`) cleanly share **subchannel 0 = `NVD_SUBCH_3D` (`0`)** once `NVC597_SET_OBJECT` is issued (or allocate `0xC597` to subchannel `0` during 3D channel setup; M5d compute-only channels only bind `0xC5C0` on `1` and `0xC5B5` on `4`). **[inference: verify whether RMAPI allocates `0xC597` on the same channel or a dedicated graphics channel before live submission.]**

### 3.2 One-Time Channel 3D State Init (`nvk_cmd_draw.c:150-604`, `nvk_queue.c:74-126`)

| Step | Method (Subch 0) | Hex Offset | Minimal Value / Purpose | Source |
| --- | --- | --- | --- | --- |
| 1 | `NVC597_SET_OBJECT` | `0x0000` | `0xC597` (`TURING_A` class ID) | `clc597.h:34`, `nvk_cmd_draw.c:150` |
| 2 | `SET_WINDOW_ORIGIN` | `0x13AC` | `MODE_UPPER_LEFT` (`0`), `FLIP_Y_FALSE` (`0`) | `clc597.h:2893`, `nvk_cmd_draw.c:499` |
| 3 | `SET_VIEWPORT_PIXEL` | `0x1924` | `CENTER_AT_HALF_INTEGERS` (`0`) | `clc597.h:3651`, `nvk_cmd_draw.c:481` |
| 4 | `SET_VIEWPORT_SCALE_OFFSET` | `0x192C` | `ENABLE_TRUE` (`1`) | `clc597.h:3656`, `nvk_cmd_draw.c:521` |
| 5 | `SET_VIEWPORT_CLIP_CONTROL` | `0x193C` | `MIN_Z_ZERO_MAX_Z_ONE_TRUE` (`1`, Metal Z `[0,1]`) \| `PIXEL_MIN_Z_CLAMP` \| `PIXEL_MAX_Z_CLAMP` \| `GEOMETRY_CLIP_WZERO_CLIP` *(NVK uses `Z_CLIP_RANGE` / `MIN_Z_ZERO_MAX_Z_ONE` dynamically)* | `clc597.h:3661-3685`, `nvk_cmd_draw.c:523` |
| 6 | `SET_CT_MRT_ENABLE` | `0x0FAC` | `V_TRUE` (`1`) | `clc597.h:1503`, `nvk_cmd_draw.c:536` |
| 7 | `SET_SHADER_LOCAL_MEMORY_WINDOW` | `0x077C` | `0xff000000` (32-bit SLM hole) | `clc597.h:802`, `nvk_cmd_draw.c:603` |
| 8 | `SET_ROOT_TABLE_VISIBILITY(0..7)` | `0x0240 + i*4` | `0x3` per binding group (if using HW root tables) | `clc597.h:349`, `nvk_cmd_draw.c:539` |
| 9 | `SET_TEX_HEADER_POOL_A..C` | `0x1574..0x157C` | GPU VA `[39:32]`, `[31:0]`, `max_index = count - 1` (needed M5e-3) | `clc597.h:3082-3088`, `nvk_queue.c:74` |
| 10 | `SET_TEX_SAMPLER_POOL_A..C` | `0x155C..0x1564` | GPU VA `[39:32]`, `[31:0]`, `max_index = count - 1` (needed M5e-3) | `clc597.h:3065-3071`, `nvk_queue.c:123` |

*(Plus `NVK`-standard defaults such as `SET_SINGLE_CT_WRITE_CONTROL = 1`, `SET_SINGLE_ROP_CONTROL = 0`, `SET_COLOR_CLAMP = 1`, `SET_PS_OUTPUT_SAMPLE_MASK_USAGE`, `SET_WINDOW_OFFSET_X/Y = 0`, `SET_WINDOW_CLIP_*` matching full render area, `SET_SCISSOR_ENABLE(0..15) = 0`; see `nvk_cmd_draw.c:269-519`.)*

### 3.3 Render Target Binding (`nvk_cmd_draw.c:1251-1382, 4018-4049`)

For 1 color target (slot `0`; disable unused slots `1..7` by writing `WIDTH = 64, HEIGHT = 0, FORMAT = V_DISABLED (0x00)`):

1. `SET_COLOR_TARGET_A(0)` (`0x0800`): `(target_addr + level_offset_B) >> 32` (`clc597.h:873`).
2. `SET_COLOR_TARGET_B(0)` (`0x0804`): `(uint32_t)(target_addr + level_offset_B)` (`clc597.h:876`).
3. `SET_COLOR_TARGET_WIDTH(0)` (`0x0808`): `level.row_stride_B / util_format_get_blocksize(p_format)` (`row_stride_el`, `nvk_cmd_draw.c:1308-1310`; in pitch mode `pitch` in bytes at line 1345).
4. `SET_COLOR_TARGET_HEIGHT(0)` (`0x080C`): `extent.height`.
5. `SET_COLOR_TARGET_FORMAT(0)` (`0x0810`): e.g. `A8B8G8R8` (`0xD5` for `RGBA8Unorm`), `A8R8G8B8` (`0xCF` for `BGRA8Unorm`), `A8RL8GL8BL8` (`0xD0` for `BGRA8Unorm_sRGB`), `RF32_GF32_BF32_AF32` (`0xC0`) (`clc597.h:885-955`).
6. `SET_COLOR_TARGET_MEMORY(0)` (`0x0814`):
   - `BLOCK_WIDTH = ONE_GOB (0)`
   - `BLOCK_HEIGHT = y_log2` (`bits 7:4`, matching `nvd_nil_layout_t.gob_height` log2, e.g. `3` for 8 GOBs)
   - `BLOCK_DEPTH = z_log2` (`bits 11:8`, `0` for 2D)
   - `LAYOUT = BLOCKLINEAR (0)` (or `PITCH (1)` for linear staging/test targets)
   - `THIRD_DIMENSION_CONTROL = THIRD_DIMENSION_DEFINES_ARRAY_SIZE (0)` (`bit 16`)
   (`clc597.h:957-979`).
7. `SET_COLOR_TARGET_THIRD_DIMENSION(0)` (`0x0818`): `1` (layers).
8. `SET_COLOR_TARGET_ARRAY_PITCH(0)` (`0x081C`): `array_stride_B >> 2` (`0` if single layer).
9. `SET_COLOR_TARGET_LAYER(0)` (`0x0820`): `0` (base array slice).
10. `SET_CT_SELECT` (`0x121C`): `target_count = 1 | (0 << 4)` (`target0 = 0`, `clc597.h:2240`).
11. `SET_CT_WRITE(0)` (`0x1A00`): `0x1111` (`R|G|B|A` bits `0, 4, 8, 12`, `clc597.h:3874`).
    For disabled slots `1..7`: `SET_CT_WRITE(i) = 0`, `SET_COLOR_TARGET_FORMAT(i) = 0`.

### 3.4 Clear Color Target (`nvk_cmd_clear.c:114-205`)

1. `SET_CLEAR_SURFACE_CONTROL` (`0x10F8`): `USE_CLEAR_RECT_TRUE` (`1 << 4`), plus `USE_SCISSOR0` / `USE_VIEWPORT_CLIP0` = `0` for full attachment clear (`clc597.h:1766`).
2. `SET_COLOR_CLEAR_VALUE(0..3)` (`0x0D80 + i*4`): RGBA float bit-patterns (`fui(r), fui(g), fui(b), fui(a)` for float/unorm targets, `clc597.h:1171`).
3. `SET_CLEAR_RECT_HORIZONTAL` (`0x0D6C`): `xmin | (xmax << 16)` (`clc597.h:1152`).
4. `SET_CLEAR_RECT_VERTICAL` (`0x0D70`): `ymin | (ymax << 16)` (`clc597.h:1156`).
5. `CLEAR_SURFACE` (`0x19D0`): `(1<<2)|(1<<3)|(1<<4)|(1<<5)` = `0x3C` (`R|G|B|A_ENABLE`, `MRT_SELECT = 0 << 6`, `RT_ARRAY_INDEX = 0 << 10`, `clc597.h:3844-3864`).

### 3.5 Viewport, Scissor & Metal Y-Up Convention (`nvk_cmd_draw.c:2587-2695`)

For viewport `(x, y, width, height, znear, zfar)`:

- **Metal vs Vulkan Y Note:** Metal clip space has `+Y` up (`-1` bottom, `+1` top) while Metal's window/framebuffer origin `(0, 0)` is top-left (`+y` down). With `SET_WINDOW_ORIGIN = { UPPER_LEFT, FLIP_Y_FALSE }`:
  - `SET_VIEWPORT_SCALE_X(0)` (`0x0A00`) = `fui(0.5f * width)`
  - `SET_VIEWPORT_SCALE_Y(0)` (`0x0A04`) = `fui(-0.5f * height)` *(flips Metal +Y up to top-down window Y; alternatively `Y_NEG_Y` in `SET_VIEWPORT_COORDINATE_SWIZZLE` **[inference]** — verify orientation & winding interaction in M5e-2!)*
  - `SET_VIEWPORT_SCALE_Z(0)` (`0x0A08`) = `fui(zfar - znear)`
  - `SET_VIEWPORT_OFFSET_X(0)` (`0x0A0C`) = `fui(x + 0.5f * width)`
  - `SET_VIEWPORT_OFFSET_Y(0)` (`0x0A10`) = `fui(y + 0.5f * height)`
  - `SET_VIEWPORT_OFFSET_Z(0)` (`0x0A14`) = `fui(znear)`
  - `SET_VIEWPORT_COORDINATE_SWIZZLE(0)` (`0x0A18`) = `+X, +Y, +Z, +W` (`0` if Y flip done via `SCALE_Y`).
- Clip box (`0x0C00..0x0C0C`):
  - `SET_VIEWPORT_CLIP_HORIZONTAL(0)` (`0x0C00`): `xmin | (width << 16)`
  - `SET_VIEWPORT_CLIP_VERTICAL(0)` (`0x0C04`): `ymin | (height << 16)`
  - `SET_VIEWPORT_CLIP_MIN_Z(0)` (`0x0C08`): `fui(zmin)`
  - `SET_VIEWPORT_CLIP_MAX_Z(0)` (`0x0C0C`): `fui(zmax)`
- Scissor (`0x0E00..0x0E08`):
  - `SET_SCISSOR_ENABLE(0)` (`0x0E00`) = `1`
  - `SET_SCISSOR_HORIZONTAL(0)` (`0x0E04`) = `xmin | (xmax << 16)`
  - `SET_SCISSOR_VERTICAL(0)` (`0x0E08`) = `ymin | (ymax << 16)`

### 3.6 Shader Upload, Stage Binding & Constant Buffer 0 (`nvk_shader.c:629-970`, `nvk_cmd_draw.c:605-697`)

- **Memory layout in GPU VA:** Aligned to **`0x80` bytes** (`128` B, `nvk_shader.c:636`). On Turing (`cls_eng3d >= TURING_A`):
  - Offset `+0x0000`: **128-byte SPHv4 (`hdr[32]`)** (`nvk_shader.c:624, 715`)
  - Offset `+0x0080`: **SM 75 SASS binary** (`nvk_shader.c:716`)
  - *(Note: `0x80` alignment + `0x80`-byte SPH naturally leaves SASS 128-byte aligned!)*
- **Bind Vertex (`idx = type = 1`) and Fragment (`idx = type = 5`)** (`clc597.h:4222-4252`, `nvk_shader.c:832-970`):
  1. `SET_PIPELINE_SHADER(idx)` (`0x2000 + idx*64`): `ENABLE_TRUE (1) | (type << 4)` -> `0x11` for VS, `0x51` for FS.
  2. `SET_PIPELINE_PROGRAM_ADDRESS_A(idx)` (`0x2014 + idx*64`): `hdr_va >> 32`.
  3. `SET_PIPELINE_PROGRAM_ADDRESS_B(idx)` (`0x2018 + idx*64`): `(uint32_t)hdr_va`.
  4. `SET_PIPELINE_REGISTER_COUNT(idx)` (`0x200C + idx*64`): `info.num_gprs`.
  5. `SET_PIPELINE_BINDING(idx)` (`0x2010 + idx*64`): `0` for VS (`MESA_SHADER_VERTEX`), `4` for FS (`MESA_SHADER_FRAGMENT`).
  6. **VS only:** `SET_MESH_CONTROL` (`0x114C`) = `0` (`ENABLE_FALSE`, `nvk_shader.c:890`).
  7. **FS only:**
     - `SET_SUBTILING_PERF_KNOB_A` (`0x0360`) = `0x10 | (0x40 << 8) | (0x16 << 16) | (0x20 << 24)` (`0x20164010`)
     - `SET_SUBTILING_PERF_KNOB_B` (`0x0364`) = `0x20`
     - `SET_API_MANDATED_EARLY_Z` (`0x0210`) = `early_fragment_tests ? 1 : 0`
     - `SET_POST_Z_PS_IMASK` (`0x0F1C`) = `post_depth_coverage ? 1 : 0`
     - `SET_ZCULL_BOUNDS` (`0x196C`) = `(writes_depth << 0) | (writes_depth << 1)`
- **Constant Buffer 0 binding (`nvk_cmd_draw.c:605-697`):**
  1. `SET_CONSTANT_BUFFER_SELECTOR_A` (`0x2380`): size in bytes (`align(cb0_size, 256)`).
  2. `SET_CONSTANT_BUFFER_SELECTOR_B` (`0x2384`): `cb0_gpu_va >> 32`.
  3. `SET_CONSTANT_BUFFER_SELECTOR_C` (`0x2388`): `(uint32_t)cb0_gpu_va`.
  4. `BIND_GROUP_CONSTANT_BUFFER(group)` (`0x2410 + group*32`): `VALID_TRUE (1) | (0 << 4)` (`slot 0`) for `group = 0` (VS) and again for `group = 4` (FS).

### 3.7 Non-Indexed Draw & Synchronization (`nvk_cmd_draw.c:4776-4792`)

On Turing (`cls_eng3d >= TURING_A`), `NVC597` uses `SET_DRAW_CONTROL_*` + `DRAW_VERTEX_ARRAY_BEGIN_END_*` rather than `NV9097_BEGIN`/`END`:

1. *(Optional, if shader/CB/descriptor data uploaded via CPU/CE prior)*:
   `INVALIDATE_SHADER_CACHES` (`0x021C`): `INSTRUCTION (1<<0) | DATA (1<<4) | CONSTANT (1<<12) | FLUSH_DATA (1<<2)`.
2. *(If using vertex buffers `[[stage_in]]` instead of `[[vertex_id]]`-only)*:
   Bind attribute format `SET_VERTEX_ATTRIBUTE_A(a)` (`0x1160 + a*4`), vertex stream `SET_VERTEX_STREAM_A_LOCATION_A/B`, `SET_VERTEX_STREAM_B_FORMAT/LOCATION_A/B`, `SET_VERTEX_STREAM_SIZE_A/B` (`0x0600`, `0x1C00`, `0x1D00`). *(Initial M5e-2 milestone can start with `[[vertex_id]]`-generated triangle before enabling `[[stage_in]]` vertex streams.)*
3. `SET_PRIMITIVE_TOPOLOGY` (`0x1970`): `0x4` (`TRIANGLELIST`, `clc597.h:3768`; or encoded in `SET_DRAW_CONTROL_A` below).
4. `SET_DRAW_CONTROL_A` (`0x0260`): `TOPOLOGY_TRIANGLES (4) | PRIMITIVE_ID_FIRST (0<<4) | INSTANCE_ID_FIRST (0<<5) | SPLIT_MODE_NORMAL_BEGIN_NORMAL_END (0<<7) | INSTANCE_ITERATE_ENABLE (1<<9)` = `0x0204` (`clc597.h:356-393`, `nvk_cmd_draw.c:4778`).
5. `SET_DRAW_CONTROL_B` (`0x0264`): `instance_count` (e.g. `1`, `clc597.h:395`).
6. `DRAW_VERTEX_ARRAY_BEGIN_END_A` (`0x0270`): `first_vertex` (e.g. `0`, `clc597.h:404`).
7. `DRAW_VERTEX_ARRAY_BEGIN_END_B` (`0x0274`): `vertex_count` (e.g. `3`, `clc597.h:407`).
8. **End-of-pass sync:** Reuse M5d GPFIFO host semaphore sequence on subchannel 0 (`NVD_SUBCH_HOST`): `WFI` (`0x0078`) + `SEM_ADDR_LO/HI` (`0x005C/0x0060`) + `SEM_PAYLOAD_LO/HI` (`0x0064/0x0068`) + `SEM_EXECUTE` (`0x006C`), or `NVC597_SET_REPORT_SEMAPHORE_A..D` (`0x1B00..0x1B0C`).

---

## 4. Minimal Metal ObjC Classes Needed for M5e

Grounded in [METAL-PLUGIN-ABI.md](file:///Volumes/Data/Projects/nvdriver-macos/docs/METAL-PLUGIN-ABI.md) (§2.2 selector table & `AppleParavirtGPUMetal` pattern) and existing `userspace/metal/NVDMetal/src/`:

1. **`NVDMTLRenderPipelineState : _MTLRenderPipelineState <MTLRenderPipelineState>`**
   - Properties: `device`, `label`, linked VS + FS `nvd_shader_t*` + `sassData` / `sphData`, color attachment `MTLPixelFormat`, `depthAttachmentPixelFormat`, varying layout metadata, `vertexStageInput` attribute mask.
   - Selectors: `dealloc`, `device`, `label`, `newVertexShaderDebugInfo`, `newFragmentShaderDebugInfo`, plus dummy/minimal reflection stubs if requested (`MTLRenderPipelineReflection`).
   - Created by overriding on `NVDMTLDevice`:
     - `newRenderPipelineStateWithDescriptor:error:`
     - `newRenderPipelineStateWithDescriptor:options:reflection:error:`
     - *(plus async `completionHandler:` variants calling the sync implementation)*.
2. **`NVDMTLRenderCommandEncoder : _MTLCommandEncoder <MTLRenderCommandEncoder>`**
   - Subclasses `_MTLCommandEncoder` directly (same pattern already used by `NVDMTLComputeCommandEncoder` and `NVDMTLBlitCommandEncoder` in `NVDMTLEncoders.m:4`, matching `AppleParavirtGPUMetal`).
   - Holds `MTLRenderPassDescriptor` snapshot (color attachment 0 texture, `loadAction`, `storeAction`, `clearColor`, optional depth attachment), bound `NVDMTLRenderPipelineState`, viewport/scissor, cull/winding, depthStencilState, per-stage (`vertex`/`fragment`) `buffers[31]`, `textures[31]`, `samplers[16]`.
   - Minimal selectors for M5e-2/M5e-3 (`METAL-PLUGIN-ABI.md:97`):
     - `endEncoding`, `setRenderPipelineState:`, `setDepthStencilState:`, `setViewport:`, `setScissorRect:`, `setCullMode:`, `setFrontFacingWinding:`, `setTriangleFillMode:`
     - `setVertexBuffer:offset:atIndex:`, `setVertexBytes:length:atIndex:`, `setVertexBufferOffset:atIndex:`
     - `setFragmentBuffer:offset:atIndex:`, `setFragmentBytes:length:atIndex:`, `setFragmentTexture:atIndex:`, `setFragmentTextures:withRange:`, `setFragmentSamplerState:atIndex:`, `setFragmentSamplerStates:withRange:`
     - `drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:` (plus 3-arg & 4-arg convenience forwarders) and `drawIndexedPrimitives:...` (stub/minimal for quad index buffer).
     - Resource residency/tracking: `useResource:usage:`, `useResource:usage:stages:` (`[_cmdBuf retainResourceIfNeeded:...]`).
3. **`NVDMTLSamplerState : _MTLSamplerState <MTLSamplerState>`**
   - Minimal selectors: `initWithDevice:samplerDescriptor:` (computes 32-byte `nvk_sampler_header` / TSC entry and allocates sampler slot in device TSC pool via backend), `device`, `label`.
   - Created via `NVDMTLDevice` `newSamplerStateWithDescriptor:`.
4. **`NVDMTLDepthStencilState : _MTLDepthStencilState <MTLDepthStencilState>`**
   - Minimal selectors: `initWithDevice:depthStencilDescriptor:`, `device`, `label`, storing `MTLCompareFunction` & `depthWriteEnabled` (needed because callers like CoreAnimation / Metal sample apps call `newDepthStencilStateWithDescriptor:` and `setDepthStencilState:` even when depth testing is `MTLCompareFunctionAlways` / off).
   - Created via `NVDMTLDevice` `newDepthStencilStateWithDescriptor:`.
5. **Existing Class Updates Required:**
   - `NVDMTLLibrary` (`NVDMTLPipeline.m:86`): Currently hardcodes `MTLFunctionTypeKernel`; must inspect AIR bitcode named metadata (`!air.kernel` -> `MTLFunctionTypeKernel`, `!air.vertex` -> `MTLFunctionTypeVertex`, `!air.fragment` -> `MTLFunctionTypeFragment`).
   - `NVDMTLCommandBuffer`: Implement `renderCommandEncoderWithDescriptor:` (appending `NVD_CMD_RENDER_PASS` / `NVD_CMD_CLEAR_CT` / `NVD_CMD_DRAW` commands onto the command buffer list, plus `presentDrawable:` hook compatibility if called).
   - `nvd_metal_backend.h`: Add `nvd_cmd_render_pass_t` (RT target, clear action/color, viewport, scissor, VS/FS shaders, VS/FS CB/texture/sampler bindings, draw arrays/indexed) and sampler/graphics-shader backend ops.

---

## 5. Staged M5e Implementation Plan

### Stage M5e-1: AIR VS/FS Parser + NAK SM 75 Compilation + 128B SPHv4

- **Scope (`userspace/air/`):**
  - Extend `nvd-air` (`ir.rs`, `parser.rs`, `ffi.rs`, `nvd_air.h`) to decode `CST_CODE` `26`, `CST_CODE_AGGREGATE`, `SHUFFLEVEC`, `EXTRACTVAL`, `INSERTVAL`, and named metadata `!air.vertex` / `!air.fragment` (inputs, outputs, interpolation tags, `air.render_target`, `air.depth`, `air.texture`, `air.sampler`).
  - Extend `nvd_air_compiler.h` / `nvd_air_compiler.c` with `nvd_air_compile_graphics_sm75(...)` lowering matched VS+FS pairs through Mesa NIR (`VARYING_SLOT_*`, `VERT_ATTRIB_GENERIC*`, `NAK_INTERP_*`, `FRAG_RESULT_*`) and `nak_compile_shader`, returning **`hdr[32]` (128B SPHv4)** + **SM 75 SASS** + attribute/varying reflection masks.
- **Verification Gate (Offline):**
  - Extend `tools/test-air-pipeline.sh` + Rust unit tests (`cargo test`) to compile `vs_vid` + `fs_solid`, `vs_main` + `fs_main` under Seatbelt `(deny iokit-open)`, assert `nir_validate_shader` passes, inspect generated `SPHV4` (`sph_type`, `omap_targets`, `imap_g_ps` interpolation bits), and disassemble NAK/SASS (`ipa`, `al2p`/`ald`/`ast`, `OpRegOut`).

### Stage M5e-2: Turing `NVC597` Render Pass & Draw Pushbuffer Encoder + First Triangle

- **Scope (`userspace/metal/NVDMetal/`):**
  - Add `NVC597` method definitions & `nvd_pushbuf_emit_3d_*` helpers in `nvd_pushbuf.h/.c` (subchannel `0`, 3D init, `SET_COLOR_TARGET_*`, `SET_CT_SELECT`, `SET_CT_WRITE`, `CLEAR_SURFACE`, `SET_VIEWPORT_*` with Metal Y-up handling, `SET_SCISSOR_*`, VS/FS SPH+SASS upload & `SET_PIPELINE_*`, CB0 bind, `SET_DRAW_CONTROL_A/B`, `DRAW_VERTEX_ARRAY_BEGIN_END_A/B`).
  - Implement `NVDMTLRenderPipelineState`, `NVDMTLRenderCommandEncoder`, `NVDMTLDepthStencilState`, `renderCommandEncoderWithDescriptor:`, and `!air.vertex`/`!air.fragment` detection in `NVDMTLLibrary`.
  - Support `[[vertex_id]]`-only triangle first, followed by `[[stage_in]]` `SET_VERTEX_ATTRIBUTE_*` / `SET_VERTEX_STREAM_*` vertex buffers.
- **Verification Gate (Offline + Mock/Decoder):**
  - Sandboxed `nvd-metal-test` compiles an MSL triangle VS+FS pipeline, encodes a render pass (`MTLLoadActionClear` + `drawPrimitives:MTLPrimitiveTypeTriangle`), and validates the generated `nvd_pushbuf` dword stream cleanly through `nvd_pb_hdr_decode()` (verifying every `C597` method offset, 128B SPH + 128B SASS alignment, CB0 VAs, and target dimensions).
  - *(Live GPU execution of the encoded `NVC597` pushbuffer on the RTX 2060 against an offscreen texture + CPU readback follows only under explicit coordinator/user approval.)*

### Stage M5e-3: Texture Sampling & `nil` TIC/TSC Descriptors for Textured Quad

- **Scope (`userspace/air/` + `userspace/metal/NVDMetal/`):**
  - Lower `@air.sample_texture_2d.v4f32` (auto, `bias`, `level`) and `@air.read_texture_2d.v4f32` in `nvd_air_compiler.c` to NIR `nir_tex_instr` (`nir_texop_tex`/`txb`/`txl`/`txf`) carrying `texture_handle` / `sampler_handle` backed by CB0 packed slots (verified via `nak_nir_lower_tex.c`).
  - Implement 32-byte TIC emission via Mesa `nil` (`nil_image_view_descriptor`, `nil/descriptor.rs`) and 32-byte TSC emission matching `nvk_sampler_get_header` (`nvk_sampler.c:148-288`) for `NVDMTLSamplerState`, backing device TIC/TSC descriptor pools bound via `SET_TEX_HEADER_POOL_A..C` (`0x1574..0x157C`) and `SET_TEX_SAMPLER_POOL_A..C` (`0x155C..0x1564`).
  - Add `drawIndexedPrimitives:` (`DRAW_INDEX_BUFFER_BEGIN_END_A/B`, index buffer bind) for textured quad rendering (target for WindowServer layer compositing).
- **Verification Gate (Offline + Mock/Decoder):**
  - Sandboxed offline test compiles `tri_tex.metal` (`vs_main` + `fs_main`) to SM 75 `TEX.B` / `TXL` / `TXF` SASS, verifies TIC & TSC 32-byte descriptors for `RGBA8Unorm`/`BGRA8Unorm` block-linear textures and linear/nearest samplers, and decodes the full `NVC597` textured-quad pushbuffer including `SET_TEX_*_POOL_*`.
