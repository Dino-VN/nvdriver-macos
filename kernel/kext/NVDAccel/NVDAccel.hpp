#ifndef NVD_ACCEL_HPP
#define NVD_ACCEL_HPP

#include <IOKit/IOLocks.h>
#include <IOKit/IOUserClient.h>
#include <IOKit/graphics/IOAccelClientConnect.h>
#include <IOKit/graphics/IOAccelerator.h>
#include <IOKit/pci/IOPCIDevice.h>
#include <pexpert/pexpert.h>
#include <stdint.h>

class NVDAccelUserClient;

// ABI structures for IOAccelerator client type 5 (IOAccelDevice2), derived from
// SystemKernelExtensions.kc (com.apple.iokit.IOAcceleratorFamily2) and
// dyld_shared_cache_x86_64h (IOAccelerator.framework).
// See docs/METAL-PLUGIN-ABI.md Section 3.3 and
// docs/metal-abi-dumps/kernel-userclient-selectors.txt.
struct NVDAccelDeviceConfigData {
    uint32_t vendor_flags;           // +0x00: PCI vendor ID + capability flags (IOAccelDeviceGetConfig[64])
    uint32_t device_type;            // +0x04: PCI device ID / device type
    uint64_t total_texture_memory;   // +0x08: totalTextureMemory() in bytes
    uint64_t total_vram_bytes;       // +0x10: total VRAM in bytes
    uint32_t num_engines;            // +0x18: engine/channel count
    uint32_t reserved0;              // +0x1c
    uint64_t max_shared_memory_size; // +0x20: getMaxWiredSysMemorySize() (IOAccelDeviceGetSharedMemorySize)
    uint64_t max_resource_size;      // +0x28: getMaxResourceSize() (IOAccelDeviceGetMaxResourceSize)
    uint64_t peer_group_id;          // +0x30: peer group ID (IOAccelDeviceGetPeerInfo)
    uint32_t peer_index;             // +0x38: peer index
    uint32_t peer_count;             // +0x3c: peer count
};
static_assert(sizeof(NVDAccelDeviceConfigData) == 64,
              "IOAccelDeviceConfigData ABI size is 64 bytes");

struct NVDAccelDeviceInfoReturnData {
    uint64_t global_trace_object_id; // +0x00: IOAccelDeviceGetGlobalTraceObjectID
    uint64_t comm_page_address;      // +0x08: mapped global comm page VA (0 in Stage 1)
    uint32_t comm_page_size;         // +0x10: mapped comm page size (0 in Stage 1)
    uint32_t reserved;               // +0x14
};
static_assert(sizeof(NVDAccelDeviceInfoReturnData) == 24,
              "IOAccelDeviceInfoReturnData ABI size is 24 bytes");

struct NVDAccelDeviceGIDGroupData {
    uint64_t start; // +0x00: inclusive start of 0x1000000-ID block
    uint64_t end;   // +0x08: exclusive end (start + 0x1000000)
};
static_assert(sizeof(NVDAccelDeviceGIDGroupData) == 16,
              "IOAccelDeviceGIDGroupData ABI size is 16 bytes");

class NVDAccel : public IOAccelerator {
    OSDeclareDefaultStructors(NVDAccel)

public:
    bool init(OSDictionary *dictionary = nullptr) override;
    IOService *probe(IOService *provider, SInt32 *score) override;
    bool start(IOService *provider) override;
    void stop(IOService *provider) override;
    void free() override;

    IOReturn newUserClient(task_t owningTask, void *securityID, UInt32 type,
                           OSDictionary *properties,
                           IOUserClient **handler) override;

    void fillDeviceConfig(NVDAccelDeviceConfigData *out) const;
    void fillDeviceName(char *out, size_t outSize) const;
    uint64_t nextGlobalObjectID();
    void nextGIDGroup(NVDAccelDeviceGIDGroupData *out);

private:
    friend class NVDAccelUserClient;

    static constexpr uint16_t kNvidiaVendorID = 0x10de;
    static constexpr uint16_t kTu106DeviceID = 0x1f08;
    static constexpr uint32_t kTu106DefaultVramMB = 6144U; // 6 GiB RTX 2060
    static constexpr uint64_t kGidGroupStride = 0x1000000ULL;

    // IOAccelerator client open types (docs/METAL-PLUGIN-ABI.md Section 3.3).
    static constexpr UInt32 kClientTypeSurface = kIOAccelSurfaceClientType;   // 0
    static constexpr UInt32 kClientTypeDevice = 5;                            // IOAccelDevice2
    static constexpr UInt32 kClientTypeSurfaceMTL = 0x20;                     // IOAccelSurfaceMTL

    static bool isDisabledByBootArg();
    static bool verifyPciIdentity(IOPCIDevice *pci, uint16_t *vendorOut,
                                  uint16_t *deviceOut, uint8_t *revOut);
    bool publishProperties();
    void logUnsupportedClientOnce(UInt32 type);

    IOPCIDevice *fPciDevice;
    IOLock *fLock;
    NVDAccelUserClient *fClients;
    bool fStopping;

    uint16_t fVendorID;
    uint16_t fDeviceID;
    uint8_t fRevisionID;
    uint64_t fBar1Bytes;
    uint64_t fVramBytes;
    uint32_t fVramMB;
    IOAccelID fAccelID;
    bool fHasAccelID;

    uint64_t fNextObjectID;
    uint64_t fNextGidBase;
    uint32_t fLoggedUnsupportedMask;
};

class NVDAccelUserClient : public IOUserClient {
    OSDeclareDefaultStructors(NVDAccelUserClient)

public:
    bool initWithTask(task_t task, void *securityID, UInt32 type,
                      OSDictionary *properties) override;
    bool start(IOService *provider) override;
    void stop(IOService *provider) override;
    void free() override;
    IOService *getService() override;
    IOReturn clientClose() override;
    IOReturn externalMethod(uint32_t selector, IOExternalMethodArguments *args,
                            IOExternalMethodDispatch *dispatch = nullptr,
                            OSObject *target = nullptr,
                            void *reference = nullptr) override;

private:
    friend class NVDAccel;

    // IOAccelDevice2::sDeviceMethods selector indices
    // (docs/metal-abi-dumps/kernel-userclient-selectors.txt lines 21-31).
    enum : uint32_t {
        kSelGetConfig = 0,              // out: 64B IOAccelDeviceConfigData
        kSelGetName = 1,                // out: 64B NUL-terminated device name
        kSelGetEventMachine = 2,        // out: 600B (Stage 2)
        kSelGetSurfaceInfo = 3,         // in: 1sc, out: 24B (Stage 2)
        kSelSetStereo = 4,              // in: 2sc (unsupported)
        kSelGetNextGlobalObjectID = 5,  // out: 8B uint64_t
        kSelGetCurrentTraceFilter = 6,  // out: 8B uint64_t
        kSelGetDeviceInfo = 7,          // out: 24B IOAccelDeviceInfoReturnData
        kSelGetNextGIDGroup = 8,        // out: 16B IOAccelDeviceGIDGroupData
        kSelSetApiProperty = 9,         // in: 16B API string (e.g. "Metal")
        kDeviceMethodCount = 10,
    };

    static const IOExternalMethodDispatch sDeviceMethods[kDeviceMethodCount];

    static IOReturn sGetConfig(OSObject *target, void *ref,
                               IOExternalMethodArguments *args);
    static IOReturn sGetName(OSObject *target, void *ref,
                             IOExternalMethodArguments *args);
    static IOReturn sGetEventMachine(OSObject *target, void *ref,
                                     IOExternalMethodArguments *args);
    static IOReturn sGetSurfaceInfo(OSObject *target, void *ref,
                                    IOExternalMethodArguments *args);
    static IOReturn sSetStereo(OSObject *target, void *ref,
                               IOExternalMethodArguments *args);
    static IOReturn sGetNextGlobalObjectID(OSObject *target, void *ref,
                                           IOExternalMethodArguments *args);
    static IOReturn sGetCurrentTraceFilter(OSObject *target, void *ref,
                                           IOExternalMethodArguments *args);
    static IOReturn sGetDeviceInfo(OSObject *target, void *ref,
                                   IOExternalMethodArguments *args);
    static IOReturn sGetNextGIDGroup(OSObject *target, void *ref,
                                     IOExternalMethodArguments *args);
    static IOReturn sSetApiProperty(OSObject *target, void *ref,
                                    IOExternalMethodArguments *args);

    void closeLocked();

    task_t fOwningTask;
    NVDAccel *fOwner;
    NVDAccelUserClient *fNextClient;
    bool fClosed;
    uint64_t fClientTraceObjectID;
    char fApiProperty[17];
};

#endif /* NVD_ACCEL_HPP */
