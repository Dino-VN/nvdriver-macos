# nvdriver-macos — Kế hoạch dự án (bản nháp v0)

Mục tiêu: driver NVIDIA **mã nguồn mở, viết từ đầu** cho macOS Intel/Hackintosh (Sequoia 15 / Tahoe 26), **chỉ dựa trên các repo của tổ chức [nvdriver](https://github.com/nvdriver)** (Rust, clean-room, MIT), phục vụ: **Core (kernel) → Metal → OpenGL → OpenCL → Video encode/decode → Vulkan → CUDA**.

Máy dev hiện tại: Ryzen 7 5700X (**không có iGPU**), RTX 2060 (TU106, Turing), macOS 26.7.3, SIP tắt, Xcode 26.5. Chưa cài Rust/meson/cmake.

---

## 1. Kết quả khảo sát

| Nguồn | Là gì | Dùng được gì cho macOS |
|---|---|---|
| [nvdriver/nvdriver-core](https://github.com/nvdriver/nvdriver-core) | ~414k dòng Rust, `#![no_std]`, `#![forbid(unsafe_code)]`, **không phụ thuộc OS**: bring-up GPU, GSP-RM, RM API, MMU, FIFO, UVM. Mọi truy cập OS đi qua HAL traits | **Nền tảng chính.** Chỉ cần viết lớp platform cho XNU (giống `src/nvidia/kernel/` của Linux và `kernel-wddm/` của Windows) |
| [nvdriver/nvdriver](https://github.com/nvdriver/nvdriver) | Kernel module Linux (`nvidia_rs.ko`), tương thích ABI 580.178.04 / GSP 620.70.06 | Tham chiếu cách nối HAL, ioctl RM API, modeset. **RTX 2060 đã chạy trên Linux: GSP-RM boot + CUDA 25/25 khớp driver gốc.** Display/graphics mới ~25% (chưa thử trên phần cứng) |
| [nvdriver/nvdriver-windows](https://github.com/nvdriver/nvdriver-windows) | Miniport WDDM, cùng core | Tham chiếu cách port core sang một kernel khác |
| [nvdriver/nvdriver-firmware](https://github.com/nvdriver/nvdriver-firmware) | Firmware GSP theo phiên bản | Nạp GSP cho TU106 |

**Điểm khác biệt sống còn so với Linux/Windows:** trên đó nvdriver chạy được với **userspace gốc của NVIDIA** (libcuda, Vulkan ICD, NVENC…). Trên macOS **không có userspace NVIDIA nào cho Turing trở lên** → toàn bộ userspace (Metal, GL, CL, Video, CUDA) phải tự làm. Thành phần bên ngoài duy nhất đề xuất dùng là Mesa **NVK + trình biên dịch NAK** (MIT), vì viết lại compiler shader cho NVIDIA là việc nhiều năm.

> [!NOTE]
> Máy này đang cài một driver NVIDIA macOS khác (kext `com.nullmoth.*`). Dự án mới **không dựa vào nó, không dùng code của nó**. Nó chỉ liên quan ở chỗ: trên volume dev phải gỡ nó ra, vì hai driver không thể cùng nhận RTX 2060.

## 2. Khả thi từng phần

| Thành phần | Khả thi? | Cách làm | Rủi ro chính |
|---|---|---|---|
| **Core (kernel)** | ✅ Cao | Kext IOKit C++ mỏng + Rust staticlib (nv-core + lớp `nv-xnu`) | Biên dịch Rust ra Mach-O cho kernel (custom target), đồng bộ ABI RM |
| **Display (màn hình)** | ⚠️ Trung bình | Bước 1: giữ framebuffer EFI/GOP. Bước 2: modeset thật qua các class display của RM (C57x trên Turing) | Phần khó nhất ở tầng kernel, nvdriver mới ~25% |
| **Vulkan** | ✅ Cao | Port NVK: viết backend `nvkmd_rm` (thay nouveau DRM) nói chuyện với kext | Mesa thay đổi nhanh |
| **Metal** | ⚠️ Khả thi, rất lớn | Plugin `MTLDriver` (private API của Metal.framework) + dịch shader AIR → NAK | API private, Apple có thể đổi theo từng bản macOS |
| **OpenGL** | ✅ Cao, khi đã có Metal | (a) `AppleMetalOpenGLRenderer` có sẵn trên Tahoe x86 → GL 4.1 *miễn phí* khi có Metal. (b) Zink → GL 4.6 cho game/Minecraft | GLDriver plugin (CGL) là private |
| **OpenCL** | ⚠️ Trung bình | rusticl (Mesa, Rust) trên Zink/NVK → OpenCL 3.0 qua ICD loader | `OpenCL.framework` hệ thống hiện chỉ thấy CPU; plugin GPU (`libCLVM*Plugin`) là private → app dùng framework hệ thống sẽ không thấy GPU trừ khi reverse plugin |
| **Video decode** | ⚠️ Trung bình | Lập trình engine NVDEC (Vulkan Video của NVK nếu có cho Turing, hoặc tự làm) | Đưa vào VideoToolbox cần bundle VA private (giống `AMDRadeonVADriver`) |
| **Video encode** | ⚠️ Trung bình–khó | Tự lập trình engine NVENC qua RM API (kênh + class NVENC mà nv-core đã cấp phát được trên Linux) | Không có API plugin encode công khai |
| **CUDA** | ⚠️ Khả thi theo tầng | Kernel đã hỗ trợ compute (đã chạy trên Linux). Userspace: tự viết `libcuda.dylib` | Không có `ptxas`/`nvcc`/cuBLAS cho macOS → xem §5 |

## 3. Kiến trúc

```mermaid
flowchart TD
    subgraph apps["Ứng dụng"]
        MA["Metal / WindowServer / CoreImage / MPS"]
        GL["OpenGL"]
        CL["OpenCL"]
        VK["Vulkan"]
        VT["VideoToolbox / FFmpeg"]
        CU["CUDA apps (llama.cpp...)"]
    end
    subgraph um["Userspace (dylib/bundle)"]
        MTL["NVDMetal.bundle (MTLDriver)"]
        AGL["AppleMetalOpenGLRenderer (có sẵn)"]
        ZINK["Zink (GL 4.6)"]
        RCL["rusticl (OpenCL 3.0)"]
        NVK["NVK + NAK (Vulkan, compiler)"]
        VID["nvd-video (NVDEC/NVENC)"]
        LCU["libcuda.dylib (Driver API)"]
        RM["librmapi: RM API client qua IOUserClient"]
    end
    subgraph kern["Kernel (kext)"]
        UC["NVDUserClient: alloc/control/free/map"]
        ACC["NVDAccel (IOAccelerator)"]
        FB["NVDFramebuffer (IOFramebuffer)"]
        CORE["NVDCore: Rust staticlib = nv-core + nv-xnu"]
    end
    GSP["GPU + firmware GSP-RM"]
    MA --> MTL
    GL --> AGL --> MTL
    GL --> ZINK --> NVK
    CL --> RCL --> ZINK
    VK --> NVK
    VT --> VID
    CU --> LCU
    MTL --> NVK
    NVK --> RM
    VID --> RM
    LCU --> RM
    RM --> UC --> CORE
    ACC --> CORE
    FB --> CORE
    CORE --> GSP
```

Tất cả userspace đi xuống cùng một điểm: **RM API** (alloc/control/free/map — cùng struct với ABI `nvidia.ko`). Nhờ vậy kernel chỉ có một giao diện để kiểm thử, và đối chiếu được với nvdriver trên Linux.

### "Metal native" nghĩa là gì — 2 lựa chọn

| | A. Metal → Vulkan | B. Metal native trên lõi NVK (đề xuất) |
|---|---|---|
| Đường đi | Metal API → gọi Vulkan API → NVK | Metal API → gọi thẳng các thư viện nội bộ của NVK (`nv_push`, `nil`, NAK) |
| Shader | AIR → SPIR-V → NIR → NAK | AIR → **NIR trực tiếp** → NAK (bỏ SPIR-V) |
| Ưu | Nhanh có hình, dùng lại toàn bộ NVK | Ít lớp, khớp ngữ nghĩa Metal hơn (argument buffer ↔ bindless, địa chỉ GPU, heap), nhanh hơn |
| Nhược | Ngữ nghĩa Metal bị ép qua Vulkan, tốn overhead | Khối lượng lớn hơn nhiều |

**Đề xuất:** làm plugin Metal có lớp backend trừu tượng. Bản đầu dùng NVK qua Vulkan để có hình sớm, sau đó chuyển dần các đường nóng (command encoding, binding, shader) sang gọi thẳng vào lõi NVK.

## 4. Lộ trình (milestones)

| # | Milestone | Đạt khi | Ước lượng* |
|---|---|---|---|
| M0 | Hạ tầng | Toolchain Rust (nightly, `build-std`), target JSON `x86_64-apple-kernel` (Mach-O, no-red-zone, soft-float), kext “hello” link được Rust; nv-core là submodule; CI chạy test offline của nv-core | 2–3 tuần |
| M1 | Kernel bring-up | Kext nhận TU106, map BAR, MSI, DMA (`IODMACommand`), nạp firmware GSP, **GSP-RM boot thành công** trên RTX 2060 | 1–2 tháng |
| M2 | RM API + công cụ | `NVDUserClient` + `librmapi`; công cụ `nvd-smi` (nhiệt độ, clock, VRAM); test copy engine + chạy kernel compute bằng QMD viết tay | 1 tháng |
| M3 | Vulkan (NVK) | Backend `nvkmd_rm` trong Mesa; `vkcube` headless; vượt một phần dEQP-VK | 1–2 tháng |
| M4 | Display + WindowServer | `NVDFramebuffer` (bước 1: GOP; bước 2: modeset/EDID/hotplug/vblank), `NVDAccel` cho IOSurface; desktop chạy trên driver mới | 2–4 tháng |
| M5 | Metal | `NVDMetal.bundle`: device/queue/buffer/texture/compute trước, rồi render, rồi WindowServer composite. Khi chạy: OpenGL 4.1 qua Apple GL-on-Metal tự có | 4–8 tháng |
| M6 | GL 4.6 + OpenCL | Zink + rusticl trên NVK; ICD loader cho OpenCL | 1–2 tháng |
| M7 | Video | NVDEC H.264/HEVC (sau đó AV1 cho Ampere+), NVENC H.264/HEVC; FFmpeg trước, VideoToolbox sau | 2–4 tháng |
| M8 | CUDA | Xem §5 | 3–6 tháng+ |

\*Ước lượng cho 1 người + AI agent, làm toàn thời gian. Tổng thể là dự án **nhiều năm** để đạt mức dùng hằng ngày. M3/M6/M7/M8 song song được với M4/M5 sau khi xong M2.

## 5. CUDA — làm đến đâu được

Kernel không phải vấn đề (RM API compute đã chạy trên 2060 ở Linux). Khó khăn nằm ở userspace:

1. **`libcuda.dylib` tự viết** (Driver API: context, stream, memory, event, module, launch). Launch qua class compute của Turing, dùng lại hạ tầng QMD/compute của NVK.
2. **Nạp cubin sm_75 có sẵn (SASS)** từ fatbin → chạy thẳng, không cần compiler. *Đây là bước có ích sớm nhất.*
3. **PTX JIT**: viết frontend PTX → NIR → NAK. Việc lớn nhưng rõ ràng, và là thứ cần để chạy mọi kernel CUDA.
4. **Toolchain trên macOS**: không có `nvcc`/`ptxas` → biên dịch bằng clang CUDA (ra PTX) + PTX JIT ở bước 3, hoặc build cubin trên Linux.
5. **Thư viện runtime**: cudart/cuBLAS/cuDNN là closed và không có bản macOS → cần cudart shim tự viết và GEMM thay thế (ví dụ CUTLASS, BSD). Mục tiêu đầu tiên thực tế: **llama.cpp ggml-cuda**.

> [!TIP]
> Khi Metal đủ vững, **PyTorch MPS / MLX / llama.cpp-Metal** cũng chạy được trên GPU (MPS có hỗ trợ GPU rời trên Mac Intel). Đây là đường ML thứ hai, song song với CUDA.

## 6. Cấu trúc repo dự kiến

```
nvdriver-macos/
├── core/                 # submodule nvdriver-core (không sửa, đẩy fix lên upstream)
├── kernel/
│   ├── nv-xnu/           # Rust: impl HAL traits cho XNU, FFI an toàn
│   ├── kext/NVDCore/     # C++ IOKit: PCI, IRQ, DMA, workloop, user client
│   ├── kext/NVDFramebuffer/
│   ├── kext/NVDAccel/
│   └── targets/x86_64-apple-kernel.json
├── userspace/
│   ├── librmapi/         # Rust: RM API client + mmap
│   ├── mesa/             # patch set: nvkmd_rm, macOS WSI, Zink, rusticl
│   ├── metal/            # NVDMetal.bundle (ObjC/C++ + Rust)
│   ├── air/              # AIR (LLVM bitcode) → NIR
│   ├── video/            # NVDEC/NVENC
│   └── cuda/             # libcuda.dylib, PTX frontend
├── tools/                # nvd-smi, test harness, trace/replay
├── package/              # install/uninstall, kmutil AuxKC, recovery
└── reference/            # clone tham khảo (gitignore)
```

## 7. An toàn khi phát triển (quan trọng)

> [!CAUTION]
> RTX 2060 đang là **GPU duy nhất xuất hình**. Ryzen 5700X không có iGPU. Kext lỗi = kernel panic / màn hình đen khi boot.

Đề xuất:
- **Volume macOS riêng để dev** (APFS volume khác, có entry OpenCore riêng), giữ nguyên volume đang dùng hằng ngày.
- Boot-arg `-nvdoff` để kext bỏ qua card; quy trình gỡ kext từ Recovery.
- **Tốt nhất: thêm một GPU AMD rẻ** được macOS hỗ trợ sẵn (RX 580/RX 6600) để xuất hình, RTX 2060 chạy headless khi bring-up M1–M3. Màn hình chỉ chuyển sang NVIDIA ở M4.
- SSH + log ra mạng / KDK kernel debugging từ máy khác.
- Phương pháp test như nvdriver: ghi trace RM API trên Linux với driver gốc → replay trên macOS.

## 8. Các quyết định cần anh chốt

1. **License**: MIT (giống nvdriver) — đồng ý chứ?
2. **Phần cứng dev**: có thêm GPU AMD / volume riêng được không?
3. **Thứ tự ưu tiên** sau M2: Metal/desktop trước (M4→M5) hay compute trước (M3→M8 CUDA)?
4. **Metal**: theo đề xuất ở trên (lớp backend, đi Vulkan trước rồi chuyển native dần) hay làm native B ngay từ đầu?
5. **Phạm vi GPU**: chỉ Turing (2060) trước, hay thiết kế cho Turing→Blackwell ngay (nv-core đã hỗ trợ)?
