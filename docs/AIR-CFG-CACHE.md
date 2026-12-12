# AIR control flow and shader cache

The Rust ports use `air_cfg_structurize.cpp` and `nvair_cache.cpp` from
[lzhoang2801/NVDriver](https://github.com/lzhoang2801/NVDriver/tree/4e79142167c4766e2fecce53abf80461b72e391b/src/userspace/nvair2nir/src).

* `Cfg::from_air` accepts the parser's branch and return terminators.
  Use `Cfg::new` for explicitly decoded switches and unreachable terminators.
  The tree describes lowering operations. Each edge carries parallel PHI copies.
* The cache uses a separate, versioned little-endian format for this project's
  compiler metadata and 32-word graphics header. It does not import native C++
  cache files. Use a trusted cache directory. Checksums detect accidental damage.

## Offline verification

With `CARGO_TARGET_DIR=$HOME/nvd-build/air`, an isolated Cargo harness imported
the two modules by path alongside the existing AIR parser and IR. This leaves
module registration to the coordinator.

* `cargo test --offline --lib` passed all 15 CFG and cache unit tests in the harness.
* `cargo test --offline --release --test traces` matched block and edge traces
  on 83,521 four-block graphs with eight branch patterns each, up to 12 steps.
* `cargo test --offline --test fixtures` built direct regions for all 12 local
  AIR fixtures. No GPU execution or NIR emission was tested.

## Third-party notice

BSD 3-Clause License

Copyright (c) 2026, lzhoang2801
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
   contributors may be used to endorse or promote products derived from
   this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
