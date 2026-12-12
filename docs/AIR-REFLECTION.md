# AIR reflection

`userspace/air/src/metallib.rs` parses the little-endian MTLB container without
copying AIR payloads. `Metallib::entry` and `entry_by_name` select slices, and
`MetallibEntry::raw_bitcode` validates a Darwin bitcode wrapper.

`userspace/air/src/metadata.rs` exposes stage entries, resource argument
semantics, Metal stage-in and output bindings, interpolation, address spaces,
workgroup attributes, function constants, mesh limits, and argument-buffer
layout reflection. `parse_air_metadata` shares the LLVM metadata graph with the
existing AIR parser. `reflect_air_arg_buffer` expands nested and array resource
layouts with bounded recursion and expansion.

Verification on 2026-12-12

- `CARGO_TARGET_DIR=$HOME/nvd-build/air cargo test --manifest-path userspace/air/Cargo.toml --offline --lib -- --include-ignored`
  passed 34 tests.
- Captured AIR fixtures `vec_add`, `vs_main`, `fs_main`, `fs_mrt_depth`, and
  `threadgroup_args` decoded successfully.
- Eleven installed Xcode/macOS metallib files provided 321 entries. Every entry
  yielded AIR bitcode and its function name and stage matched the metadata
  reflection API.
