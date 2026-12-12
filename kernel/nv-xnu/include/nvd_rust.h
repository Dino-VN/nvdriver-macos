#ifndef NVD_RUST_H
#define NVD_RUST_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* IOService owns the provider through the lifetime of any returned session. */
bool nvd_rust_probe(void *pci, void **inventory);
bool nvd_rust_bringup(void *pci, uint8_t level, const void *firmware, size_t bytes,
                     void **session);
void nvd_rust_stop(void *session);
void nvd_rust_inventory_free(void *inventory);

typedef struct NvdDisplayInfo {
    uint64_t base_addr; /* CPU physical address. The GPU uses its DMA mapper. */
    uint64_t bytes;
    uint32_t width;
    uint32_t height;
    uint32_t stride;
    uint32_t refresh_millihz;
    uint32_t display_id;
    uint32_t edid_bytes;
} NvdDisplayInfo;

typedef struct NvdDisplayMode {
    uint64_t pixel_clock_hz;
    uint32_t width;
    uint32_t height;
    uint32_t stride;
    uint32_t refresh_millihz;
    uint32_t h_blank;
    uint32_t h_sync_offset;
    uint32_t h_sync_width;
    uint32_t v_blank;
    uint32_t v_sync_offset;
    uint32_t v_sync_width;
    uint32_t flags; /* bit 0: +hsync, bit 1: +vsync */
} NvdDisplayMode;

/* Start on the boot worker before it publishes the live level 9 session. */
bool nvd_rust_start_display(void *session);
/* Under the session lock. Requires GPU heaps and a BAR1-visible active scanout. */
bool nvd_rust_metal_ready(const void *session);
/* Under the session lock. Map takes ownership of the prepared DMA handle
 * even on failure. Zero means that no mapping token was published. */
uint64_t nvd_rust_accel_map(void *session, uintptr_t accelerator, uintptr_t task,
                             void *dma, uint64_t address, uint64_t length, bool read_only);
bool nvd_rust_accel_unmap(void *session, uintptr_t accelerator, uintptr_t task,
                          uint64_t token);
enum {
    NVD_DISPLAY_UNCHANGED,
    NVD_DISPLAY_WITHDRAW,
    NVD_DISPLAY_READY,
    NVD_DISPLAY_STOPPED,
};
/* Samples and services display connections under NVDCore's session lock. */
uint32_t nvd_rust_poll_display(void *session);
/* Borrow the retained diagnostics while holding the session lock. Copy before
 * releasing the lock or making any mutable session call. */
bool nvd_rust_display_diagnostics(const void *session, const uint8_t **bytes,
                                  size_t *length);
/* Snapshot an active XRGB8888 surface and optionally copy its raw EDID. */
bool nvd_rust_display_scanout(const void *session, NvdDisplayInfo *info,
                              uint8_t *edid, size_t capacity);
/* Enumerate supported progressive EDID modes for the active connector. */
size_t nvd_rust_display_modes(const void *session, NvdDisplayMode *modes,
                              size_t capacity);
/* Switch within the live link bandwidth and existing scanout allocations. */
bool nvd_rust_set_display_mode(void *session, uint32_t width, uint32_t height,
                               uint32_t refresh_millihz);

/* NVDCore's lock serializes use of its inventory, session and user clients. */
typedef struct NvdUcLayout {
    size_t header_bytes;
    size_t response_bytes;
    size_t params_bytes;
    uint64_t params_address;
} NvdUcLayout;

enum {
    NVD_UC_OK,
    NVD_UC_BAD_ARGUMENT,
    NVD_UC_NO_SPACE,
    NVD_UC_UNSUPPORTED,
};

enum {
    NVD_UC_INVALID_COOKIE,
    NVD_UC_MAP_SLOT,
    NVD_UC_EVENT_QUEUE,
};

size_t nvd_rust_uc_inline_limit(void);
uint32_t nvd_rust_uc_plan(uint32_t selector, const void *input, size_t input_bytes,
                          const uint64_t *scalars, size_t scalar_count,
                          size_t output_capacity, size_t scalar_capacity, NvdUcLayout *layout);
void *nvd_rust_uc_create(void *owner);
uint32_t nvd_rust_uc_import_surface(void *client, uint32_t root, uint32_t device,
                                    uint32_t memory, void *dma, uint64_t bytes);
void nvd_rust_uc_close(void *client, void *session);
uint32_t nvd_rust_uc_mapping_cache(const void *client, uint32_t cookie);
uint32_t nvd_rust_uc_dispatch(void *client, const void *inventory, void *session,
                              uint32_t selector, void *header, size_t header_bytes,
                              void *params, size_t params_bytes, uint64_t *output_scalars,
                              size_t scalar_count, bool *copy_params);
uint32_t nvd_rust_uc_decode_cookie(uint32_t cookie);
void *nvd_rust_uc_mapping(const void *client, uint32_t cookie, bool *read_only);
bool nvd_rust_uc_is_event_notification(uint32_t type);

/* C++ owns these prepared DMA handles and IOMemoryDescriptor mappings. */
void *nvd_xnu_uc_allocate_system(void *owner, uint64_t bytes);
void nvd_xnu_uc_retain_buffer(void *buffer);
void nvd_xnu_uc_release_buffer(void *buffer);
void *nvd_xnu_uc_create_mapping(void *owner, void *buffer, uint64_t offset, uint64_t bytes);
void nvd_xnu_uc_release_mapping(void *owner, void *memory);
void *nvd_xnu_uc_map_physical(void *owner, uint64_t physical, uint64_t bytes);

/* Kernel allocation and logging shims used by libnv_xnu.a. */
void *nvd_xnu_alloc_zero(size_t size, size_t align);
void nvd_xnu_free(void *ptr, size_t size, size_t align);
void nvd_xnu_log(const uint8_t *ptr, size_t len);
__attribute__((noreturn)) void nvd_xnu_panic(const uint8_t *msg);

#ifdef __cplusplus
}
#endif

#endif
