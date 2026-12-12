# M4c Turing NVDisplay Stage 2

`kernel/nv-display` is a standalone `no_std` Rust library with `alloc` and
forbidden unsafe code. `Stage2` selects an advertised progressive 1920×1080
timing that rounds to 240 Hz, trains a single DP stream, and presents two
linear 32-bit RGB scanout buffers on head 0 and window 0. The backend owns
the RM session, DMA memory, BAR access, and presentation completion.

The EDID decoder validates the base header, extension count, and checksum of
every 128-byte block. It retains the original blocks for DDC, decodes base and
CTA detailed timings, and reads DisplayID sections and their Type I/VII
descriptors. An EDID DTD supplies the geometry, sync polarity, clock in 10 kHz
units, and image dimensions in millimetres. [VESA E-EDID A2 §3.10](https://glenwing.github.io/docs/VESA-EEDID-A2.pdf)
· [CTA-861-G](https://glenwing.github.io/docs/CTA-861-G.pdf)
· [VESA DisplayID](https://vesa.org/vesa-standards/)
· [nv-core EDID decoder](../core/nv-core/src/gpu/display_kms.rs#L42)

## R580 display controls

The command names below follow R580. The four IDs grouped as modeset
supervisors in the display plan resolve to DFP information, SOR assignment,
DP training, and DP capabilities. The reference DP path brackets training
with SOR flush, powers the monitor, and submits Core and Window updates.
[Reference command IDs](../reference/nvdriver/kernel-open/nvidia-modeset/nvidia_rs_modeset.c#L322)
· [Reference DP commit](../reference/nvdriver/kernel-open/nvidia-modeset/nvidia_rs_modeset.c#L2881)

| Command | R580 operation | Bytes | Principal byte offsets |
|---|---|---:|---|
| `0x00730102` | SYSTEM_GET_NUM_HEADS | 12 | flags `+04`, heads `+08` |
| `0x00730107` | SYSTEM_GET_SUPPORTED | 12 | display mask `+04`, DDC mask `+08` |
| `0x00730108` | SYSTEM_GET_CONNECT_STATE | 16 | flags `+04`, mask `+08`, retry ms `+0c` |
| `0x00730240` | SPECIFIC_GET_TYPE | 12 | display ID `+04`, type `+08` |
| `0x00730245` | SPECIFIC_GET_EDID_V2 | 2,064 | display ID `+04`, buffer size `+08`, flags `+0c`, data `+10` |
| `0x00730250` | SPECIFIC_GET_CONNECTOR_DATA | 72 | display ID `+04`, count `+10`, four 12-byte records `+14` |
| `0x0073028b` | SPECIFIC_OR_GET_INFO | 56 | index `+08`, type `+0c`, protocol `+10` |
| `0x00730295` | SPECIFIC_SET_MONITOR_POWER | 20 | display ID `+04`, power `+08`, head `+0c` |
| `0x00731140` | DFP_GET_INFO | 16 | display ID `+04`, flags `+08`, UHBR `+0c` |
| `0x00731152` | DFP_ASSIGN_SOR | 80 | display ID `+04`, exclusion `+08`, tagged list `+28`, stride 8 |
| `0x00731341` | DP_AUXCH_CTRL | 48 | opcode `+0c`, address `+10`, data `+14`, size `+24`, reply type `+28` |
| `0x00731343` | DP_CTRL | 28 | display ID `+04`, command `+08`, data `+0c`, errors `+10` |
| `0x00731369` | DP_GET_CAPS | 60 | SOR `+04`, rate enum `+08`, DP versions `+0c`, UHBR `+10` |
| `0x50700457` | SET_SOR_FLUSH_MODE | 20 | display root object, SOR `+04`, enable `+08`, immediate `+09`, heads `+0c` |

The DP request combines the SOR's maximum rate with the receiver's DPCD
`0x000–0x002` capabilities. Lane count and rate occupy data bits `4:0` and
`15:8`. Bit 18 enables enhanced framing when advertised. The selected link
and fallback response must carry the EDID pixel clock at 24 bits per pixel
after 8b/10b coding. A 594 MHz mode fits in four HBR2 lanes. SOR flush exit
sets `bImmediate=1`.
[Reference discovery layouts](../reference/nvdriver/kernel-open/nvidia-modeset/nvidia_rs_modeset.c#L514)
· [Reference SOR controls](../reference/nvdriver/kernel-open/nvidia-modeset/nvidia_rs_modeset.c#L2369)
· [Reference DP controls](../reference/nvdriver/kernel-open/nvidia-modeset/nvidia_rs_modeset.c#L2583)
· [NVIDIA R580 control headers](https://github.com/NVIDIA/open-gpu-kernel-modules/tree/580.95.05/src/common/sdk/nvidia/inc/ctrl)

## Instance memory and display methods

The backend supplies a zeroed 64 KiB VRAM instance block registered with GSP
via internal control `0x20800a49`. The first `0x2000` bytes contain 1,024
eight-byte hash buckets. Each stores the ContextDMA handle, followed by
`client[13:0] | descriptor_index << 14 | channel << 25`. The five descriptor
dwords live in a 32-byte slot at `descriptor_index << 5`. They encode flags
and the base and inclusive limit in 256-byte units. The base is 4 KiB aligned,
and each descriptor describes a contiguous physical VRAM or coherent system
range. Binding writes the descriptor before its hash entry and flushes VRAM
visibility. Unbinding clears the hash entry and releases the descriptor slot
when its last binding goes away.
[Instance registration](../reference/nvdriver/src/nvidia/kernel/ga10x.rs#L1303)
· [Descriptor and hash ABI](../reference/nvdriver/src/nvidia/kernel/gsp_route.rs#L5611)
· [Framebuffer flush](../reference/nvdriver/src/nvidia/kernel/ga10x_mem.rs#L274)

| Class | Methods and aperture |
|---|---|
| `NVC57D` Core DMA | BAR0 `0x680000`. `SOR_SET_CONTROL` at `0x0300 + 0x20*sor`. Window ownership and usage at `0x1000/0x1004/0x1010 + 0x80*window`. Head methods use `0x2000 + 0x400*head`, with output and head control `+004/+008`, clock and clock limit `+00c/+028`, scaler `+014`, clock configuration `+01c`, display ID `+020`, usage bounds `+030`, viewport `+048/+04c/+058`, raster `+064/+068/+06c/+070`, and cursor disable `+09c`. Core `UPDATE` is `0x0200`. |
| `NVC57E` Window DMA | BAR0 `0x690000 + 0x1000*window`. Surface size `0x0224`, storage `0x0228=0x10`, format `0x022c` (`0xe6` XRGB, `0xcf` ARGB), pitch `0x0230` in 64-byte units, ISO context `0x0240`, relative offset `0x0260` in 256-byte units, input point `0x0290`, input/output sizes `0x0298/0x02a4`, present control `0x0308`, and `UPDATE` `0x0200`. |
| `NVC57A` CursorImm PIO | BAR0 `0x6d8000 + 0x1000*head`. Check for two free words at `+008`, write signed XY to `+208`, then write zero to `+200`. |

DMA method headers are `(1 << 18) | method_byte_offset`. The adapter
registers each 4 KiB ring with internal control `0x20800a58` before the
40-byte channel allocation. It handles ring space, wrap at the 0x0fd0 PUT
limit, write barriers, and channel completion. `LAST_DATA` enable uses
head timing status W1C at `0x611800 + 4*head` and a preserved-bit update
at `0x611d80 + 4*head`, both using bit 1.
[TU10x classes](../core/nv-core/src/gpu/display.rs#L117)
· [nv-core pushbuffers](../core/nv-core/src/gpu/nvdisp_pushbuf.rs#L79)
· [Reference channel registration](../reference/nvdriver/src/nvidia/kernel/gsp_route.rs#L5465)
· [Reference Core and Window methods](../reference/nvdriver/kernel-open/nvidia-modeset/nvidia_rs_modeset.c#L2884)
· [NVIDIA class definitions](https://github.com/NVIDIA/open-gpu-doc/tree/master/classes/display)
· [Turing timing interrupt registers](https://github.com/NVIDIA/open-gpu-doc/blob/master/manuals/turing/tu102/dev_display_withoffset.ref.txt#L2901)

## NVDCore and NVDFramebuffer integration

1. NVDCore supplies a serialized `DisplayBackend` on its GSP work loop.
   Route the private channel control through GSP's internal RM handles,
   and allocate Display Common and Display Root under the display client's
   device. Allocate SF User under its subdevice.
2. Reserve the active GOP range. Allocate two CPU-mappable scanout ranges
   from BAR1-accessible VRAM, initialize their pixels, and keep the rings and
   scanout contexts alive until hardware is quiescent. Present completion
   must cover buffer release as well as GET progression. A pre-PUT failure
   permits a flip retry. An ambiguous update requires session recovery.
3. NVDFramebuffer supplies `ActiveDisplay.edid` blocks to `getDDCBlock`
   and maps only the active scanout range through its framebuffer aperture.
   Publish the actual EDID timing and pitch. Route page flips through
   `Stage2::flip`, and dispatch `LAST_DATA` to `IOFramebuffer::handleVBL`.

TU106 hardware verification is pending. Check GSP EDID/AUX replies, SOR
assignment and training at the negotiated rate, Core and Window completion,
the monitor's 240 Hz signal lock, both scanout addresses, and MSI `LAST_DATA`
delivery. Confirm firmware supervisor event handling and GOP handoff during
coordinator-controlled hardware integration.

## Offline verification

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="$HOME/nvd-build/nv-display"
cargo test --manifest-path kernel/nv-display/Cargo.toml
cargo +nightly rustc -Zjson-target-spec -Zbuild-std=core,alloc \
  --manifest-path kernel/nv-display/Cargo.toml \
  --target kernel/targets/x86_64-apple-kernel.json --release -- --emit=link,llvm-ir,obj
cargo fmt --manifest-path kernel/nv-display/Cargo.toml --check
CARGO_TARGET_DIR="$HOME/nvd-build/nv-display-clippy" \
  cargo clippy --manifest-path kernel/nv-display/Cargo.toml --all-targets -- -D warnings
```

All 15 host tests passed. Coverage includes the 594 MHz DTD, CTA and DisplayID
timings, checksum and bounds failures, the wire ABI, descriptor words, hash
collisions and unbinding, exact Core/Window packets, and mock DP bring-up and
page flips. Formatting and Clippy passed. Nightly 1.102.0 successfully built
the kernel target and reported a future-compatibility warning for target-feature
attributes in the toolchain's `core`.

```sh
nvd_out="$CARGO_TARGET_DIR/x86_64-apple-kernel/release/build/nv-display"
file "$nvd_out"/*/out/nv_display-*.o
xcrun llvm-objdump -d "$nvd_out"/*/out/nv_display-*.o > "$CARGO_TARGET_DIR/kernel-disassembly.txt"
rg -n '%(xmm|ymm|zmm|mm)[0-9]+|%st\([0-7]\)' "$CARGO_TARGET_DIR/kernel-disassembly.txt"
python3 - "$nvd_out"/*/out/nv_display-*.ll <<'PY'
import re
import sys
from pathlib import Path

for name in sys.argv[1:]:
    ir = Path(name).read_text()
    groups = dict(re.findall(r"(?m)^attributes #(\d+) = \{ ([^\n]+) \}", ir))
    functions = re.findall(r"(?m)^define [^\n]+", ir)
    assert functions
    for function in functions:
        group = re.search(r" #(\d+)\b", function)
        assert group and "noredzone" in groups[group[1]].split(), function
    print(f"{Path(name).name}: {len(functions)} function definitions with noredzone")
PY
```

The object is x86_64 Mach-O. The disassembly scan returned zero register matches
and the LLVM IR check confirmed `noredzone` on all 45 function definitions.
