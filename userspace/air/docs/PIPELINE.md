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
regenerates the two `tools/texture_smoke.metal` captures with IOKit opens
denied. Otherwise place `texture_compute.air` and `texture_fragment.air` in
`$NVD_BUILD/air`. The tests check separate slot pairs in NAK assembly.
`--test-nir` also compiles F7H in memory when the system MPSImage library
contains that entry.

The offline run compiled 22 captures to 16-byte-aligned SM75 binaries.
F7H produced 1,696 bytes, five samples, one store and no scratch storage.
The checks cover code generation only. Runtime descriptor setup and
rendered output have not been verified.
