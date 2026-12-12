# Standalone Mesa NVIDIA compiler

The base is tag `mesa-26.3.1`, commit `fec8830e9c94b1d67f3d8469467d5529fb2978cd`.
[Mesa release notes](https://docs.mesa3d.org/relnotes/26.3.1.html)

- [0001](patches/0001-build-standalone-nouveau-compiler.patch) adds
  `-Dnouveau-compiler=true`. It enables full NIR, Mesa's Rust compiler bindings,
  NAK, nil, and NVIDIA class generation. NAK's DRM bindings are used by NVK's
  hardware tests and stay under that build configuration. The option also picks
  up the project CLI if its Meson directory is present in the Mesa tree.

## Host tools

Run from the nvdriver-macos checkout. The Mesa checkout and build outputs go on
APFS. Mesa 26.3.1 requires Python 3.10 or newer. The commands below use
CPython 3.12.16, Rust 1.100.0, and the Xcode 26.5 toolchain.

```sh
export NVD_PROJECT="$(pwd -P)"
export NVD_BUILD="$HOME/nvd-build"
export NVD_MESA="$HOME/nvd-src/mesa"
mkdir -p "$NVD_BUILD" "$HOME/nvd-src"

python3 -m venv "$NVD_BUILD/bootstrap"
"$NVD_BUILD/bootstrap/bin/python" -m pip install uv==0.13.13
"$NVD_BUILD/bootstrap/bin/uv" python install 3.12.16
"$NVD_BUILD/bootstrap/bin/uv" venv --seed --python 3.12.16 "$NVD_BUILD/venv"
"$NVD_BUILD/venv/bin/python" -m pip install \
  meson==1.11.2 ninja==1.13.2 mako==1.3.12 pyyaml==6.0.3 packaging==26.3

if [ ! -x "$HOME/.cargo/bin/rustup" ]; then
  curl -fsSL https://sh.rustup.rs -o "$NVD_BUILD/rustup-init.sh"
  sh "$NVD_BUILD/rustup-init.sh" -y --profile minimal \
    --default-toolchain 1.100.0 --no-modify-path
fi
export PATH="$NVD_BUILD/venv/bin:$HOME/.cargo/bin:$PATH"
rustup toolchain install 1.100.0 --profile minimal
export RUSTUP_TOOLCHAIN=1.100.0
CARGO_TARGET_DIR="$NVD_BUILD/cargo-tools" cargo install --locked --version 0.72.1 bindgen-cli
CARGO_TARGET_DIR="$NVD_BUILD/cargo-tools" cargo install --locked --version 0.28.0 cbindgen
```

Xcode provides bison 2.3 and flex 2.6.4. The compiler targets only require
Python and Rust for code generation. Bindgen loads Xcode's libclang.

## Configure and build

```sh
git clone --depth 1 --branch mesa-26.3.1 \
  https://gitlab.freedesktop.org/mesa/mesa.git "$NVD_MESA"
git -C "$NVD_MESA" rev-parse HEAD
git -C "$NVD_MESA" apply "$NVD_PROJECT"/userspace/mesa/patches/*.patch
ln -s "$NVD_PROJECT/userspace/tools/nvd-shaderc" "$NVD_MESA/src/nouveau/nvd-shaderc"

export SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"
export LIBCLANG_PATH="$(dirname "$(xcrun -f clang)")/../lib"

meson setup "$NVD_BUILD/mesa" "$NVD_MESA" \
  -Dnouveau-compiler=true -Dvulkan-drivers= -Dgallium-drivers= -Dplatforms= \
  -Dopengl=false -Dglx=disabled -Degl=disabled -Dgbm=disabled \
  -Dllvm=disabled -Dshader-cache=disabled -Dmesa-clc=auto -Dtools=nir
meson compile -C "$NVD_BUILD/mesa" -j 8 nvd-shaderc spirv2nir
```

The CLI is at `$NVD_BUILD/mesa/src/nouveau/nvd-shaderc/nvd-shaderc`.
Run the build command again after editing the tool. The fixture commands,
compiler output, and AIR frontend notes are in [NAK-ON-MACOS.md](../../docs/NAK-ON-MACOS.md).
