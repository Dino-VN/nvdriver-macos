// SPDX-License-Identifier: MIT
#ifndef NVD_QUEUE_BRIDGE_HPP
#define NVD_QUEUE_BRIDGE_HPP

#if defined(KERNEL)
#include <IOKit/IOUserClient.h>
#endif

inline constexpr char kNVDOpenQueueRMClient[] = "NVDCoreOpenQueueRMClient";

// A notification is only a hint. The accelerator re-reads readiness from
// its own PCI sibling, including when it starts after that sibling.
inline constexpr char kNVDMetalReady[] = "NVDMetalReady";
inline constexpr char kNVDRefreshMetal[] = "NVDAccel2RefreshMetal";

// Kernel-only callPlatformFunction arguments. Success returns a held client.
struct NVDQueueRMOpen {
    task_t task;
    IOUserClient *queue;
    IOUserClient *client;
};

// Fixed VA range in kernel/nv-xnu/src/gpu_rm.rs, from State::default's
// next_va up to (but excluding) CONTEXT_VA_START. TU106 uses 4 KiB leaves.
inline constexpr uint64_t kNVDAccelVAStart = 64ULL << 30;
inline constexpr uint64_t kNVDAccelVABytes = (960ULL << 30) - kNVDAccelVAStart;
inline constexpr uint64_t kNVDAccelMaxMapBytes = 64ULL << 20;
inline constexpr char kNVDMapAccelMemory[] = "NVDCoreMapAccelMemory";
inline constexpr char kNVDUnmapAccelMemory[] = "NVDCoreUnmapAccelMemory";

// Kernel-only. Owner is the IOAccelTask identity, valid until unmap. Map a
// complete page-aligned descriptor at a fixed address. On success NVDCore
// owns an independent DMA pin. Unmap consumes accelerator, owner and token.
struct NVDAccelMemoryMapRequest {
    IOService *accelerator;
    OSObject *owner;
    IOMemoryDescriptor *memory;
    uint64_t offset;
    uint64_t length;
    uint64_t address;
    bool readOnly;
    uint64_t token;
};

// Private type-8 selectors. The payloads follow NVDCore's RM UAPI.
inline constexpr uint32_t kNVDQueueRMBase = 0x100;
inline constexpr uint32_t kNVDQueueRMCount = 9; // OpenClient through RmUnmapMemoryDma.
// Six input scalars: client, device, fresh memory handle, IOSurface ID,
// allocation bytes and caller base address. No output. Never forward as RM 9.
inline constexpr uint32_t kNVDQueueImportSurface = 0x109;
inline constexpr char kNVDImportQueueSurface[] = "NVDCoreImportQueueSurface";

// Borrowed for the platform call. The DMA pin takes independent references
// to the backing descriptor and surface lease. caller is wired for InOut
// only for the page identity check and is never used as DMA backing.
struct NVDQueueSurfaceImport {
    uint32_t client, device, memory;
    uint64_t bytes;
    IOMemoryDescriptor *descriptor;
    OSObject *surface;
    IOMemoryDescriptor *caller;
};

#endif
