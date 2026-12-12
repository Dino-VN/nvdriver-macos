#include "nvd_rust.h"

#include <IOKit/IOLib.h>
#include <kern/debug.h>
#include <string.h>

extern "C" {

void *nvd_xnu_alloc_zero(size_t size, size_t align) {
    if (size == 0) {
        return nullptr;
    }
    if (align <= 1) {
        return IOMallocZero(static_cast<vm_size_t>(size));
    }
    void *ptr = IOMallocAligned(
        static_cast<vm_size_t>(size),
        static_cast<vm_offset_t>(align));
    if (ptr != nullptr) {
        bzero(ptr, size);
    }
    return ptr;
}

void nvd_xnu_free(void *ptr, size_t size, size_t align) {
    if (ptr == nullptr || size == 0) {
        return;
    }
    if (align <= 1) {
        IOFree(ptr, static_cast<vm_size_t>(size));
    } else {
        IOFreeAligned(ptr, static_cast<vm_size_t>(size));
    }
}

void nvd_xnu_log(const uint8_t *ptr, size_t len) {
    if (ptr == nullptr || len == 0) {
        return;
    }
    constexpr size_t kMaxLogBytes = 512;
    const int clamped = static_cast<int>(len > kMaxLogBytes ? kMaxLogBytes : len);
    IOLog("NVDCore[rust]: %.*s\n", clamped, reinterpret_cast<const char *>(ptr));
}

__attribute__((noreturn)) void nvd_xnu_panic(const uint8_t *msg) {
    const char *text = (msg != nullptr)
        ? reinterpret_cast<const char *>(msg)
        : "NVDCore Rust panic (null message)";
    IOLog("NVDCore[rust] PANIC: %s\n", text);
    panic("%s", text);
}

} // extern "C"
