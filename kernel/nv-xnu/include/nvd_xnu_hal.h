#ifndef NVD_XNU_HAL_H
#define NVD_XNU_HAL_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct NvdPciInfo {
    uint64_t bar0;
    uint64_t bar1;
    uint64_t bar3;
    uint64_t bdf;
    uint64_t page_size;
    uint64_t max_user_va;
    uint32_t link_cap;
    uint8_t behind_bridge;
    uint8_t flr_supported;
    uint8_t upstream_aspm;
    uint8_t function;
    uint8_t interrupt_line;
    uint64_t bar0_size;
    uint64_t bar1_size;
} NvdPciInfo;

uint8_t nvd_xnu_config_read8(void *pci, uint32_t offset);
uint16_t nvd_xnu_config_read16(void *pci, uint32_t offset);
uint32_t nvd_xnu_config_read32(void *pci, uint32_t offset);
void nvd_xnu_config_write8(void *pci, uint32_t offset, uint8_t value);
void nvd_xnu_config_write16(void *pci, uint32_t offset, uint16_t value);
void nvd_xnu_config_write32(void *pci, uint32_t offset, uint32_t value);
bool nvd_xnu_memory_enable(void *pci, bool enable);
bool nvd_xnu_bus_master(void *pci, bool enable);
typedef struct NvdBootConsole {
    uint64_t bar1_offset;
    uint32_t width;
    uint32_t height;
    uint32_t row_bytes;
} NvdBootConsole;

void nvd_xnu_pci_info(void *pci, NvdPciInfo *info);
bool nvd_xnu_boot_console_size(void *pci, uint32_t *width, uint32_t *height);
bool nvd_xnu_boot_console_info(void *pci, NvdBootConsole *info);

void *nvd_xnu_bar_map(void *pci, uint8_t bar);
void *nvd_xnu_bar_map_range(void *pci, uint8_t bar, uint64_t offset, uint64_t length);
void *nvd_xnu_bar_map_range_uncached(void *pci, uint8_t bar, uint64_t offset, uint64_t length);
void nvd_xnu_bar_unmap(void *bar);
bool nvd_xnu_mmio_read32(void *bar, uint64_t offset, uint32_t *value);
bool nvd_xnu_mmio_write32(void *bar, uint64_t offset, uint32_t value);
bool nvd_xnu_mmio_read64(void *bar, uint64_t offset, uint64_t *value);
bool nvd_xnu_mmio_write64(void *bar, uint64_t offset, uint64_t value);

typedef struct NvdDmaInfo {
    void *handle;
    void *cpu;
    uint64_t iova;
} NvdDmaInfo;

/* Scatter backing accepts 4 KiB pages. Walk the IOVA runs with dma_segment. */
bool nvd_xnu_dma_alloc(void *pci, size_t bytes, size_t alignment, bool scatter,
                       NvdDmaInfo *info);
/* Retains and prepares an existing complete descriptor without a CPU alias. */
void *nvd_xnu_dma_import(void *pci, void *descriptor, size_t bytes, bool read_only,
                         void *lease, void *caller);
bool nvd_xnu_dma_segment(void *handle, uint64_t offset,
                         uint64_t *iova, uint64_t *bytes);
bool nvd_xnu_dma_physical(void *handle, uint64_t *base);
bool nvd_xnu_dma_read32(void *handle, uint64_t offset, uint32_t *value);
bool nvd_xnu_dma_write32(void *handle, uint64_t offset, uint32_t value);
void nvd_xnu_dma_free(void *handle);
void nvd_xnu_dma_retain(void *handle);
void *nvd_xnu_dma_descriptor(void *handle);
void nvd_xnu_dma_quarantine(void *handle);
void nvd_xnu_io_fence(void);

uint64_t nvd_xnu_now_ns(void);
uint32_t nvd_xnu_process_id(void);
void nvd_xnu_delay_us(uint32_t us);
void nvd_xnu_sleep_ms(uint32_t ms);

void *nvd_xnu_mutex_alloc(void);
void nvd_xnu_mutex_free(void *lock);
void nvd_xnu_mutex_lock(void *lock);
void nvd_xnu_mutex_unlock(void *lock);
void *nvd_xnu_spin_alloc(void);
void nvd_xnu_spin_free(void *lock);
bool nvd_xnu_spin_lock_irqsave(void *lock);
void nvd_xnu_spin_unlock_irqrestore(void *lock, bool state);
int32_t nvd_xnu_msi_index(void *pci);

#ifdef __cplusplus
}
#endif

#endif
