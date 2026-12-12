#include "NVDCore.hpp"
#include "NVDFirmwareStart.hpp"
#include "NVDQueueBridge.hpp"
#include "NVDScanout.hpp"
#include "NVDUserClient.hpp"
#include "nvd_rust.h"
#include "nvd_xnu_hal.h"

#include <IOKit/IOLib.h>
#include <IOKit/IOPlatformExpert.h>
#include <kern/clock.h>
#include <libkern/c++/OSArray.h>
#include <libkern/c++/OSData.h>
#include <libkern/c++/OSDictionary.h>
#include <libkern/c++/OSNumber.h>
#include <libkern/c++/OSSymbol.h>
#include <mach/clock_types.h>
#include <pexpert/pexpert.h>

#ifdef NVD_EARLY_FIRMWARE
// NVDEarlyFirmware.s links the complete, verified ELF into read-only storage.
extern "C" const uint8_t nvd_early_firmware[];
extern "C" const uint32_t nvd_early_firmware_size;
#endif

#define super IOService
OSDefineMetaClassAndStructors(NVDCore, IOService)

namespace {

bool disabled() {
    int value = 0;
    return PE_parse_boot_argn("-nvdoff", &value, sizeof(value));
}

uint8_t bringupLevel() {
    int level = 0;
    if (!PE_parse_boot_argn("nvdbringup", &level, sizeof(level))) {
        PE_parse_boot_argn("nvdbug", &level, sizeof(level));
    }
    if (level < 0 || level > 9) {
        IOLog("NVDCore: invalid bring-up level %d; defaulting to 0\n", level);
        return 0;
    }
    return static_cast<uint8_t>(level);
}

bool displayEnabled() {
    int enabled = 0;
    return PE_parse_boot_argn("nvddisp", &enabled, sizeof(enabled)) && enabled == 1;
}

} // namespace

bool NVDCore::init(OSDictionary *dictionary) {
    if (!super::init(dictionary)) {
        return false;
    }
    fPciDevice = nullptr;
    fLock = nullptr;
    fRequestWorker = fBootWorker = nullptr;
    fDisplayWorker = nullptr;
    fRequestTag = kOSKextRequestTagInvalid;
    fFirmware = nullptr;
    fStagedFirmware = nullptr;
    fStagedTotalSize = 0;
    fStagedReceived = 0;
    fStopping = false;
    fRequestPending = fBootPending = fDisplayPending = false;
    fLevel = 0;
    fInventory = nullptr;
    fSession = nullptr;
    fClients = nullptr;
    fPciOpen = false;
    fIrqLoop = nullptr;
    fIrqSource = nullptr;
    return true;
}

IOService *NVDCore::probe(IOService *provider, SInt32 *score) {
    if (disabled()) {
        IOLog("NVDCore: disabled via -nvdoff boot-arg\n");
        return nullptr;
    }
    return super::probe(provider, score);
}

bool NVDCore::start(IOService *provider) {
    if (disabled() || !super::start(provider)) {
        return false;
    }
    fPciDevice = OSDynamicCast(IOPCIDevice, provider);
    if (!fPciDevice || !nvd_rust_probe(fPciDevice, &fInventory)) {
        fPciDevice = nullptr;
        super::stop(provider);
        return false;
    }

    fLock = IOLockAlloc();
    if (!fLock) {
        fPciDevice = nullptr;
        super::stop(provider);
        return false;
    }
    fLevel = bringupLevel();
    fBootWorker = thread_call_allocate(bootFirmware, this);
    if (!fBootWorker) {
        IOLockFree(fLock);
        fLock = nullptr;
        fPciDevice = nullptr;
        super::stop(provider);
        return false;
    }
#ifdef NVD_EARLY_FIRMWARE
    int early = 0;
    const bool optedIn = PE_parse_boot_argn("nvdearlyfw", &early, sizeof(early)) && early == 1;
    auto mode = nvdFirmwareStart(fLevel, displayEnabled(), true, optedIn);
    // Queue the normal boot worker without waiting for a userspace loader.
    // OSData.h: withBytesNoCopy borrows storage. The image lives for the
    // entire kext lifetime and bootFirmware only reads getBytesNoCopy().
    if (mode == NVDFirmwareStart::Embedded) {
        fFirmware = OSData::withBytesNoCopy(const_cast<uint8_t *>(nvd_early_firmware),
                                            nvd_early_firmware_size);
        if (fFirmware) {
            IOLockLock(fLock);
            fBootPending = true;
            thread_call_enter(fBootWorker);
            IOLockUnlock(fLock);
        } else {
            mode = NVDFirmwareStart::Manual;
        }
    }
#else
    const auto mode = nvdFirmwareStart(fLevel, displayEnabled(), false, false);
#endif
    if (mode == NVDFirmwareStart::Manual && fLevel == 9) {
        setProperty("NVDFirmwareDeferred", kOSBooleanTrue);
        IOLog("NVDCore: preserving GOP, waiting for explicit StageFirmware\n");
    }
    if (mode == NVDFirmwareStart::Resource) {
        fRequestWorker = thread_call_allocate(requestFirmware, this);
        if (!fRequestWorker) {
            thread_call_free(fBootWorker);
            fBootWorker = nullptr;
            IOLockFree(fLock);
            fLock = nullptr;
            fPciDevice = nullptr;
            super::stop(provider);
            return false;
        }
        IOLockLock(fLock);
        fRequestPending = true;
        thread_call_enter(fRequestWorker);
        IOLockUnlock(fLock);
    }
    registerService();
    return true;
}

IOReturn NVDCore::newUserClient(task_t owningTask, void *securityID, UInt32 type,
                                OSDictionary *properties, IOUserClient **handler) {
    if (!handler || !owningTask) {
        return kIOReturnBadArgument;
    }
    *handler = nullptr;
    if (type != 0) {
        return kIOReturnUnsupported;
    }
    return openRMClient(owningTask, securityID, properties, nullptr, handler);
}

IOReturn NVDCore::openRMClient(task_t task, void *securityID, OSDictionary *properties,
                               IOUserClient *mappingOwner, IOUserClient **handler) {
    if (!fLock) {
        return kIOReturnNotReady;
    }
    auto *client = new NVDUserClient;
    if (!client) {
        return kIOReturnNoMemory;
    }
    if (!client->initWithTask(task, securityID, 0, properties)) {
        client->release();
        return kIOReturnNoResources;
    }
    client->fMappingOwner = mappingOwner;
    if (!client->attach(this)) {
        client->release();
        return kIOReturnNotAttached;
    }
    if (!client->start(this)) {
        client->detach(this);
        client->release();
        return kIOReturnNotOpen;
    }
    *handler = client;
    return kIOReturnSuccess;
}

void NVDCore::requestFirmware(thread_call_param_t owner, thread_call_param_t) {
    auto *self = static_cast<NVDCore *>(owner);
    // A successful request owns a reference until callback or cancellation.
    self->retain();
    OSKextRequestTag tag = kOSKextRequestTagInvalid;
    const auto status = OSKextRequestResource(
        "org.nvdriver.NVDCore", "gsp_tu10x.bin", resourceReady, self, &tag);
    if (status != kOSReturnSuccess) {
        IOLog("NVDCore: gsp_tu10x.bin request failed (%#x)\n", status);
        self->release();
    } else {
        self->fRequestTag = tag;
    }
    self->finishWorker(self->fRequestPending);
}

void NVDCore::resourceReady(OSKextRequestTag, OSReturn result, const void *data,
                            uint32_t size, void *owner) {
    auto *self = static_cast<NVDCore *>(owner);
    // OSKextLib.h limits the data lifetime to the callback. Copy it for the worker.
    constexpr uint32_t kMaxFirmwareSize = 64U << 20;
    OSData *firmware = nullptr;
    if (result == kOSReturnSuccess && data && size && size <= kMaxFirmwareSize) {
        firmware = OSData::withBytes(data, size);
    }
    IOLockLock(self->fLock);
    // A late resource callback must not start a second session or replace
    // an image already accepted from StageFirmware.
    if (!self->fStopping && firmware && !self->fBootPending && !self->fFirmware &&
        !self->fSession && !self->fStagedFirmware) {
        self->fFirmware = firmware;
        firmware = nullptr;
        self->fBootPending = true;
        thread_call_enter(self->fBootWorker);
    } else if (!self->fStopping && !firmware) {
        IOLog("NVDCore: gsp_tu10x.bin unavailable (%#x, %u bytes)\n", result, size);
    }
    IOLockUnlock(self->fLock);
    if (firmware) {
        firmware->release();
    }
    self->release();
}

void NVDCore::bootFirmware(thread_call_param_t owner, thread_call_param_t) {
    auto *self = static_cast<NVDCore *>(owner);
    IOLockLock(self->fLock);
    auto *firmware = self->fFirmware;
    self->fFirmware = nullptr;
    const bool stopping = self->fStopping;
    const uint8_t level = self->fLevel;
    IOLockUnlock(self->fLock);
    if (!firmware) {
        self->finishWorker(self->fBootPending);
        return;
    }
    if (!stopping && self->fPciDevice->open(self)) {
        void *session = nullptr;
        self->fPciOpen = true;
        const bool enableDisplay = displayEnabled();
#ifdef NVD_EARLY_FIRMWARE
        // OSData::withBytesNoCopy preserves the embedded pointer. A manual
        // upload (including fallback after allocation failure) owns a copy.
        // XNU IOPlatformExpert.cpp:setConsoleInfo -> i386/pe_init.c and
        // video_console.c:gc_pause. Pause text and progress while GSP changes
        // BAR1. ReleaseScreen would instead relinquish console ownership.
        auto *platform = self->getPlatform();
        const bool embedded = firmware->getBytesNoCopy() == nvd_early_firmware;
        const bool paused = embedded && enableDisplay && level == 9 && platform &&
            platform->setConsoleInfo(nullptr, kPEDisableScreen) == kIOReturnSuccess;
#endif
        // IOLog can write to the GOP console. Defer the normal level 9
        // message until display startup has validated BAR1 or rolled back.
        nvd_rust_bringup(self->fPciDevice, level, firmware->getBytesNoCopy(),
                         firmware->getLength(), &session);
        const bool displayReady = session && enableDisplay && nvd_rust_start_display(session);
#ifdef NVD_EARLY_FIRMWARE
        // Balance the pause even on firmware failure or BAR1 rollback.
        if (paused) {
            const auto status = platform->setConsoleInfo(nullptr, kPEEnableScreen);
            if (status != kIOReturnSuccess) {
                IOLog("NVDCore: console resume failed (%#x)\n", status);
            }
        }
        if (embedded) {
            self->setProperty("NVDBootConsolePauseAccepted", paused ? kOSBooleanTrue : kOSBooleanFalse);
        }
#endif
        if (session) {
            IOLog("NVDCore: TU106 GSP ready level=%u (%u bytes), display=%s\n",
                  level, firmware->getLength(),
                  !enableDisplay ? "disabled" : (displayReady ? "ready" : "unavailable"));
            self->prepareInterrupt();
            IOLockLock(self->fLock);
            self->fSession = session;
            IOLockUnlock(self->fLock);
            self->publishDisplayDiagnostics();
            if (displayReady) {
                self->publishDisplay();
            }
            IOLockLock(self->fLock);
            if (enableDisplay && !self->fStopping) {
                self->fDisplayWorker = thread_call_allocate(pollDisplay, self);
                if (self->fDisplayWorker) {
                    self->scheduleDisplayPoll();
                } else {
                    IOLog("NVDCore: failed to allocate display connection worker\n");
                }
            }
            IOLockUnlock(self->fLock);
        } else {
            self->fPciDevice->close(self);
            self->fPciOpen = false;
        }
    } else if (!stopping) {
        IOLog("NVDCore: could not open TU106 PCI provider\n");
    }
    firmware->release();
    self->finishWorker(self->fBootPending);
}

// The caller holds fLock. Stop cancels the call after it has set fStopping.
void NVDCore::scheduleDisplayPoll() {
    uint64_t deadline = 0;
    clock_interval_to_deadline(500, NSEC_PER_MSEC, &deadline);
    fDisplayPending = true;
    thread_call_enter_delayed(fDisplayWorker, deadline);
}

void NVDCore::pollDisplay(thread_call_param_t owner, thread_call_param_t) {
    auto *self = static_cast<NVDCore *>(owner);
    IOLockLock(self->fLock);
    const uint32_t result = self->fStopping ? NVD_DISPLAY_STOPPED
                                           : nvd_rust_poll_display(self->fSession);
    IOLockUnlock(self->fLock);
    if (result != NVD_DISPLAY_UNCHANGED) {
        self->publishDisplayDiagnostics();
    }
    if (result == NVD_DISPLAY_WITHDRAW) {
        self->removeProperty("NVDDisplay");
        self->removeProperty("NVDDisplayModes");
        self->syncMetalReadiness();
    } else if (result == NVD_DISPLAY_READY) {
        self->publishDisplay();
    }
    IOLockLock(self->fLock);
    if (!self->fStopping && result != NVD_DISPLAY_STOPPED) {
        self->scheduleDisplayPoll();
    } else {
        self->fDisplayPending = false;
        IOLockWakeup(self->fLock, &self->fDisplayPending, false);
    }
    IOLockUnlock(self->fLock);
}

void NVDCore::publishDisplayDiagnostics() {
    const uint8_t *bytes = nullptr;
    size_t length = 0;
    IOLockLock(fLock);
    const bool available = !fStopping &&
        nvd_rust_display_diagnostics(fSession, &bytes, &length);
    auto *data = available ? OSData::withBytes(bytes, static_cast<unsigned int>(length))
                           : nullptr;
    IOLockUnlock(fLock);
    if (data) {
        setProperty("NVDDisplayDiagnostics", data);
        data->release();
    }
}

bool NVDCore::getDisplayScanout(NvdDisplayInfo &info, uint8_t *edid, size_t capacity) {
    if (!fLock) {
        return false;
    }
    IOLockLock(fLock);
    const bool available = !fStopping &&
        nvd_rust_display_scanout(fSession, &info, edid, capacity);
    IOLockUnlock(fLock);
    return available;
}

void NVDCore::syncMetalReadiness() {
    IOLockLock(fLock);
    const bool ready = !fStopping && fLevel == 9 && nvd_rust_metal_ready(fSession);
    if (!ready || !setProperty(kNVDMetalReady, kOSBooleanTrue)) {
        removeProperty(kNVDMetalReady);
    }
    IOLockUnlock(fLock);

    // As with NVDFramebufferSyncDisplay, never call a sibling under fLock.
    if (auto *children = fPciDevice->getChildIterator(gIOServicePlane)) {
        while (auto *obj = children->getNextObject()) {
            auto *service = OSDynamicCast(IOService, obj);
            if (service && service->metaCast("NVDAccel2")) {
                service->callPlatformFunction(kNVDRefreshMetal, false, this, nullptr, nullptr, nullptr);
            }
        }
        children->release();
    }
}

void NVDCore::publishDisplay() {
    NvdDisplayInfo info = {};
    uint8_t edid[2048]; // nv-display rm_ctrl.rs: EDID_MAX_BYTES.
    if (!getDisplayScanout(info, edid, sizeof(edid))) {
        return;
    }
    const struct {
        const char *name;
        uint32_t value;
    } fields[] = {
        {"Width", info.width},
        {"Height", info.height},
        {"Stride", info.stride},
        {"RefreshMilliHz", info.refresh_millihz},
        {"DisplayID", info.display_id},
    };
    auto *properties = OSDictionary::withCapacity(sizeof(fields) / sizeof(fields[0]) + 1);
    auto *data = OSData::withBytes(edid, info.edid_bytes);
    if (properties && data) {
        bool ready = properties->setObject("EDID", data);
        for (const auto &field : fields) {
            auto *number = OSNumber::withNumber(field.value, 32);
            ready = ready && number && properties->setObject(field.name, number);
            if (number) {
                number->release();
            }
        }
        if (ready) {
            setProperty("NVDDisplay", properties);
        }
    }
    if (data) {
        data->release();
    }
    if (properties) {
        properties->release();
    }

    constexpr size_t kMaxModes = 32;
    NvdDisplayMode modes[kMaxModes];
    size_t modeCount = 0;
    if (fLock) {
        IOLockLock(fLock);
        if (!fStopping && fSession) {
            modeCount = nvd_rust_display_modes(fSession, modes, kMaxModes);
        }
        IOLockUnlock(fLock);
    }
    if (modeCount > 0) {
        auto *array = OSArray::withCapacity(static_cast<unsigned int>(modeCount));
        if (array) {
            for (size_t i = 0; i < modeCount; ++i) {
                auto *dict = OSDictionary::withCapacity(12);
                if (!dict) {
                    continue;
                }
                const struct {
                    const char *name;
                    uint64_t value;
                    unsigned int bits;
                } mfields[] = {
                    {"PixelClockHz", modes[i].pixel_clock_hz, 64},
                    {"Width", modes[i].width, 32},
                    {"Height", modes[i].height, 32},
                    {"Stride", modes[i].stride, 32},
                    {"RefreshMilliHz", modes[i].refresh_millihz, 32},
                    {"HBlank", modes[i].h_blank, 32},
                    {"HSyncOffset", modes[i].h_sync_offset, 32},
                    {"HSyncWidth", modes[i].h_sync_width, 32},
                    {"VBlank", modes[i].v_blank, 32},
                    {"VSyncOffset", modes[i].v_sync_offset, 32},
                    {"VSyncWidth", modes[i].v_sync_width, 32},
                    {"Flags", modes[i].flags, 32},
                };
                bool ok = true;
                for (const auto &mf : mfields) {
                    auto *num = OSNumber::withNumber(mf.value, mf.bits);
                    ok = ok && num && dict->setObject(mf.name, num);
                    if (num) {
                        num->release();
                    }
                }
                if (ok) {
                    array->setObject(dict);
                }
                dict->release();
            }
            setProperty("NVDDisplayModes", array);
            array->release();
        }
    } else {
        removeProperty("NVDDisplayModes");
    }

    syncMetalReadiness();

    // Notify sibling NVDFramebuffer (if active via nvdfb=1) so it immediately
    // ingests EDID + modes and fires kIOFBConnectInterruptType to resense.
    if (fPciDevice) {
        if (auto *children = fPciDevice->getChildIterator(gIOServicePlane)) {
            while (auto *obj = children->getNextObject()) {
                auto *service = OSDynamicCast(IOService, obj);
                const char *name = service ? service->getName(gIOServicePlane) : nullptr;
                if (name && strcmp(name, "NVDFramebuffer") == 0) {
                    service->callPlatformFunction("NVDFramebufferSyncDisplay", false,
                                                  this, nullptr, nullptr, nullptr);
                    break;
                }
            }
            children->release();
        }
    }
}

IOReturn NVDCore::callPlatformFunction(const OSSymbol *functionName, bool waitForFunction,
                                       void *param1, void *param2, void *param3, void *param4) {
    if (functionName && functionName->isEqualTo(kNVDPresentScanout)) {
        auto *request = static_cast<const nvdpipe::Present *>(param1);
        if (!request || !fLock) return kIOReturnBadArgument;
        NvdDisplayInfo info = {};
        IOLockLock(fLock);
        const bool ok = !fStopping && fLevel == 9 && fSession && nvd_rust_metal_ready(fSession) &&
            nvd_rust_display_scanout(fSession, &info, nullptr, 0) &&
            request->apply({info.base_addr, info.width, info.height, info.stride}, info.bytes);
        IOLockUnlock(fLock);
        return ok ? kIOReturnSuccess : kIOReturnOffline;
    }
    const bool map = functionName && functionName->isEqualTo(kNVDMapAccelMemory);
    if (map || (functionName && functionName->isEqualTo(kNVDUnmapAccelMemory))) {
        auto *request = static_cast<NVDAccelMemoryMapRequest *>(param1);
        if (!request || !request->accelerator || !request->owner || !fLock) {
            return kIOReturnBadArgument;
        }
        if (map && (request->token || !request->memory || request->offset ||
                    !request->length || request->length > kNVDAccelMaxMapBytes ||
                    request->length % PAGE_SIZE || request->address % PAGE_SIZE ||
                    request->address < kNVDAccelVAStart ||
                    request->address > kNVDAccelVAStart + kNVDAccelVABytes - request->length)) {
            return kIOReturnBadArgument;
        }
        const auto accelerator = reinterpret_cast<uintptr_t>(request->accelerator);
        const auto owner = reinterpret_cast<uintptr_t>(request->owner);
        auto *provider = map ? request->accelerator->getProvider() : nullptr;
        IOReturn result = kIOReturnNotReady;
        IOLockLock(fLock);
        if (!fStopping && fSession && fLevel == 9) {
            // Unmap is also valid after accelerator detach or display loss.
            // Rust checks the original accelerator, task and token together.
            if (!map) {
                result = nvd_rust_accel_unmap(fSession, accelerator, owner, request->token)
                    ? kIOReturnSuccess : kIOReturnError;
            } else if (!provider || provider != fPciDevice) {
                result = kIOReturnNotAttached;
            } else if (nvd_rust_metal_ready(fSession)) {
                void *dma = nvd_xnu_dma_import(fPciDevice, request->memory, request->length,
                                              request->readOnly, nullptr, nullptr);
                if (dma) {
                    request->token = nvd_rust_accel_map(fSession, accelerator, owner, dma,
                                                        request->address, request->length,
                                                        request->readOnly);
                    result = request->token ? kIOReturnSuccess : kIOReturnError;
                } else {
                    result = kIOReturnNoResources;
                }
            }
        }
        IOLockUnlock(fLock);
        return result;
    }
    if (functionName && functionName->isEqualTo(kNVDOpenQueueRMClient)) {
        auto *request = static_cast<NVDQueueRMOpen *>(param1);
        if (!request || !request->queue || !request->task) {
            return kIOReturnBadArgument;
        }
        request->client = nullptr;
        auto *accelerator = request->queue->getProvider();
        if (!accelerator || !fPciDevice || accelerator->getProvider() != fPciDevice) {
            return kIOReturnNotAttached;
        }
        return openRMClient(request->task, nullptr, nullptr, request->queue, &request->client);
    }
    if (functionName && functionName->isEqualTo("NVDCoreSetDisplayMode")) {
        if (!fLock) {
            return kIOReturnNotReady;
        }
        const uint32_t width = static_cast<uint32_t>(reinterpret_cast<uintptr_t>(param1));
        const uint32_t height = static_cast<uint32_t>(reinterpret_cast<uintptr_t>(param2));
        const uint32_t refreshMilliHz = static_cast<uint32_t>(reinterpret_cast<uintptr_t>(param3));
        if (!width || !height) {
            return kIOReturnBadArgument;
        }
        IOLockLock(fLock);
        const bool ok = !fStopping && fSession &&
            nvd_rust_set_display_mode(fSession, width, height, refreshMilliHz);
        IOLockUnlock(fLock);
        publishDisplayDiagnostics();
        if (ok) {
            publishDisplay();
            return kIOReturnSuccess;
        }
        NvdDisplayInfo info = {};
        if (!getDisplayScanout(info)) {
            removeProperty("NVDDisplay");
            removeProperty("NVDDisplayModes");
            syncMetalReadiness();
        }
        return kIOReturnUnsupported;
    }
    return super::callPlatformFunction(functionName, waitForFunction, param1, param2, param3, param4);
}

IOReturn NVDCore::stageFirmwareChunk(uint32_t totalSize, uint32_t offset, const uint8_t *bytes,
                                     uint32_t length, uint32_t requestedLevel) {
    // 64 MiB hard cap matches resourceReady().
    constexpr uint32_t kMaxFirmwareSize = 64U << 20;
    if (!fLock || !fBootWorker) {
        return kIOReturnNotReady;
    }
    if (totalSize == 0 || totalSize > kMaxFirmwareSize ||
        offset > totalSize || length > totalSize - offset ||
        (length > 0 && !bytes) || requestedLevel > 9) {
        return kIOReturnBadArgument;
    }

    uint8_t *oldBuffer = nullptr;
    uint32_t oldSize = 0;
    uint8_t *newBuffer = nullptr;

    // Allocate staging buffer outside fLock when starting a new upload at offset 0.
    if (offset == 0) {
        newBuffer = static_cast<uint8_t *>(IOMalloc(totalSize));
        if (!newBuffer) {
            return kIOReturnNoMemory;
        }
    }

    IOLockLock(fLock);
    if (fStopping) {
        IOLockUnlock(fLock);
        if (newBuffer) {
            IOFree(newBuffer, totalSize);
        }
        return kIOReturnNotOpen;
    }
    if (fSession || fBootPending || fFirmware) {
        IOLockUnlock(fLock);
        if (newBuffer) {
            IOFree(newBuffer, totalSize);
        }
        return kIOReturnBusy;
    }

    if (offset == 0) {
        oldBuffer = fStagedFirmware;
        oldSize = fStagedTotalSize;
        fStagedFirmware = newBuffer;
        fStagedTotalSize = totalSize;
        fStagedReceived = 0;
        newBuffer = nullptr;
    } else if (!fStagedFirmware || fStagedTotalSize != totalSize || offset != fStagedReceived) {
        IOLockUnlock(fLock);
        return kIOReturnBadArgument;
    }

    if (length > 0) {
        bcopy(bytes, fStagedFirmware + offset, length);
        fStagedReceived += length;
    }

    bool complete = (fStagedReceived == fStagedTotalSize);
    uint8_t *completedBuf = nullptr;
    uint32_t completedSize = 0;
    if (complete) {
        completedBuf = fStagedFirmware;
        completedSize = fStagedTotalSize;
        fStagedFirmware = nullptr;
        fStagedTotalSize = 0;
        fStagedReceived = 0;
        if (requestedLevel > 0) {
            fLevel = static_cast<uint8_t>(requestedLevel);
        } else if (fLevel == 0) {
            fLevel = 9;
        }
    }
    IOLockUnlock(fLock);

    if (oldBuffer) {
        IOFree(oldBuffer, oldSize);
    }

    if (!complete) {
        return kIOReturnSuccess;
    }

    // Wrap the completed firmware in OSData outside fLock, then kick fBootWorker.
    OSData *firmware = OSData::withBytes(completedBuf, completedSize);
    IOFree(completedBuf, completedSize);
    if (!firmware) {
        return kIOReturnNoMemory;
    }

    IOLockLock(fLock);
    if (fStopping || fSession || fBootPending || fFirmware) {
        IOLockUnlock(fLock);
        firmware->release();
        return kIOReturnBusy;
    }
    fFirmware = firmware;
    fBootPending = true;
    removeProperty("NVDFirmwareDeferred");
    thread_call_enter(fBootWorker);
    IOLockUnlock(fLock);

    return kIOReturnSuccess;
}

void NVDCore::finishWorker(bool &pending) {
    IOLockLock(fLock);
    pending = false;
    IOLockWakeup(fLock, &pending, false);
    IOLockUnlock(fLock);
}

void NVDCore::joinWorker(thread_call_t worker, bool &pending) {
    IOLockLock(fLock);
    if (pending && thread_call_cancel(worker)) {
        pending = false;
    }
    while (pending) {
        IOLockSleep(fLock, &pending, THREAD_UNINT);
    }
    IOLockUnlock(fLock);
}

bool NVDCore::irqFilter(OSObject *, IOFilterInterruptEventSource *) {
    return false;
}

void NVDCore::irqAction(OSObject *, IOInterruptEventSource *, int) {}

void NVDCore::prepareInterrupt() {
    const int index = nvd_xnu_msi_index(fPciDevice);
    if (index < 0) {
        return;
    }
    auto *loop = IOWorkLoop::workLoop();
    auto *source = IOFilterInterruptEventSource::filterInterruptEventSource(
        this, irqAction, irqFilter, fPciDevice, index);
    if (loop && source && loop->addEventSource(source) == kIOReturnSuccess) {
        // Boot polls the queues. Leave the workloop source disabled until it
        // has a GSP/display dispatcher and the GPU interrupt mask is ready.
        source->disable();
        fIrqLoop = loop;
        fIrqSource = source;
        return;
    }
    if (source) {
        source->release();
    }
    if (loop) {
        loop->release();
    }
}

void NVDCore::stop(IOService *provider) {
    if (fLock) {
        IOLockLock(fLock);
        fStopping = true;
        for (auto *client = fClients; client; client = client->fNextClient) {
            client->closeLocked();
        }
        IOLockUnlock(fLock);
    }

    if (fRequestWorker) {
        joinWorker(fRequestWorker, fRequestPending);
        if (fRequestTag != kOSKextRequestTagInvalid) {
            void *owner = nullptr;
            if (OSKextCancelRequest(fRequestTag, &owner) == kOSReturnSuccess) {
                static_cast<NVDCore *>(owner)->release();
            }
            fRequestTag = kOSKextRequestTagInvalid;
        }
        thread_call_free(fRequestWorker);
        fRequestWorker = nullptr;
    }
    if (fBootWorker) {
        joinWorker(fBootWorker, fBootPending);
        thread_call_free(fBootWorker);
        fBootWorker = nullptr;
    }
    if (fDisplayWorker) {
        joinWorker(fDisplayWorker, fDisplayPending);
        thread_call_free(fDisplayWorker);
        fDisplayWorker = nullptr;
    }
    if (fFirmware) {
        fFirmware->release();
        fFirmware = nullptr;
    }
    if (fStagedFirmware) {
        IOFree(fStagedFirmware, fStagedTotalSize);
        fStagedFirmware = nullptr;
        fStagedTotalSize = 0;
        fStagedReceived = 0;
    }

    if (fIrqSource) {
        fIrqSource->disable();
        fIrqLoop->removeEventSource(fIrqSource);
        fIrqSource->release();
        fIrqLoop->release();
        fIrqSource = nullptr;
        fIrqLoop = nullptr;
    }
    removeProperty("NVDDisplay");
    removeProperty("NVDDisplayModes");
    syncMetalReadiness();
    nvd_rust_stop(fSession);
    fSession = nullptr;
    if (fPciOpen) {
        fPciDevice->close(this);
        fPciOpen = false;
    }
    fPciDevice = nullptr;
    super::stop(provider);
}

void NVDCore::free() {
    nvd_rust_inventory_free(fInventory);
    if (fLock) {
        IOLockFree(fLock);
    }
    super::free();
}
