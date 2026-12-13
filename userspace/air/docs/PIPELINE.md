# Offline AIR compilation

Run from the repository root with Rust on PATH and a built Mesa tree in
`$HOME/nvd-build/mesa`. The default Cargo build keeps the C parser independent
of Mesa. The bridge enables the `mesa` feature and links the Rust compiler,
C ABI wrappers, NIR shim and Mesa archives.

```sh
export NVD_BUILD="$HOME/nvd-build" CARGO_TARGET_DIR="$HOME/nvd-build/air"
cargo test --offline --manifest-path userspace/air/Cargo.toml --lib
bash userspace/air/bridge/build.sh
bash userspace/air/bridge/build.sh --test-nir
bash userspace/air/bridge/build.sh --test-air
"$CARGO_TARGET_DIR/nvd-air2sass" "$NVD_BUILD/air-3d-probe/fs_user.air" \
  "$CARGO_TARGET_DIR/fs_user.sass" --dump-nir > "$CARGO_TARGET_DIR/fs_user.nak"
```

The CLI reads the selected entry's stage. Dynamic memory for the
`threadgroup_args` capture requires `--threadgroup-bytes=0:260` and
`--threadgroup-bytes=2:1024`. The C API returns owned SASS and optional
NAK text. Release them together with `nvd_air_compile_result_free`.

## Vertex inputs

AIR `air.vertex_input` locations select `VERT_ATTRIB_GENERIC0 + i`.
The vertex compiler returns masks for required attributes and float/half
inputs separately from the shader buffer mask. Metal validates those masks
against the vertex descriptor and snapshots the stream layout at pipeline
creation. Fetch uses 32-bit lanes and converts to narrower AIR types.

The sandboxed `nvd-metal-triangle --offline` test checks C597 stream
addresses, sizes, stride, attribute offsets and UInt16/UInt32 indexed draws.
It also checks rejection of missing streams and invalid index ranges.
These checks do not exercise live rasterization.

## Textures

Direct `texture2d<float>` and sampler bindings use independent Metal slots
0 through 15. Bind each descriptor at index `slot + 1` in its own pool.
Mesa's `nak_nir_lower_tex.c` combines the low 20 texture bits with the high
12 sampler bits. The shader passes float coordinates through. The bound
sampler and texture descriptors select pixel or normalized coordinates
(see Mesa `nvk_sampler.c`, `FLOAT_COORD_NORMALIZATION`). The C result flag
`samples_texture_0` reports a sample or fetch from slot zero only.

The compiler lowers integer fetches with offsets, float4 samples, width
and height queries, and mip-zero image stores. Outside fragment shaders,
implicit samples use level zero and bias becomes the level. Sparse residency,
nonzero sample offsets, minimum LOD clamps, resource arrays and nonzero
store mips are unsupported. Stage I/O uses reflected locations, with
implicit varyings assigned independently per entry. The compiler does
not link varying names across stages.

The MPSImage F7H regression uses the default false value of the
`kUseSoftwareLinearFilter` function constant. Lowering checks the constructor,
selected helper path and private texture wrapper before promoting its single
store. Software filtering specialization is unsupported.

## Offline checks

`--test-air` uses local compute and graphics captures. When the offline
`air-tests/nvd-msl2air` tool and project NVDMetal bundle are available, it
regenerates captures from `tools/texture_smoke.metal` and
`tools/vertex_smoke.metal` with IOKit opens denied. Otherwise place
`texture_compute.air`, `texture_fragment.air` and `vertex_fetch.air` in
`$NVD_BUILD/air`. The tests check texture slot pairs and the NAK attribute
loads for `float4` at location 3 and `half2` at location 7.
`--test-nir` also compiles F7H in memory when the system MPSImage library
contains that entry.

The offline run compiled 22 captures to 16-byte-aligned SM75 binaries.
F7H produced 1,696 bytes, five samples, one store and no scratch storage.
The checks cover code generation only. Runtime descriptor setup and
rendered output have not been verified.

## QuartzCore and RenderBox switch coverage (25G342)

LLVM's classic switch record (12) uses a relative selector in AIR 2.8 and
absolute integer constant IDs for cases. The CFG dispatcher compares unsigned
keys at the selector width and applies PHI copies on the selected edge.
The parser also handles unreachable (15), floating negation (56) and freeze
(58). For shaders using freeze, explicit undefined constants and shuffle
lanes take zero. RenderBox's `llvm.fmuladd` lowers to NIR `ffma`.

The commands above passed locally with 71 Rust tests and six linked tests.
`--test-air` captured `switch_fragment` through the sandboxed offline bundle
and compiled it to 1,712 bytes of SM75 code (107 instructions). `--test-nir`
compiled QuartzCore's `image_rect_blit_vert_lpf` and `image_rect_blit_vert_lph`
to 7,520 bytes each (470 instructions) and checked the four successors of
`fixed_vert_lph_gen` block 0. That entry still stops at global %17
(`vry_has_color_per`) in block 21. Its function constant initialization is
unresolved. The library did not contain `VfxXgb`. Live presentation is untested.

The optional `cargo test --offline --lib -- --ignored` metadata comparison
with `NVD_METALLIB_FIXTURES` set to RenderBox's default library fails at
entry 17 (`__RB::C0`). Its MTLB stage is unknown and the AIR metadata reader
falls back to compute for unclassified functions.
