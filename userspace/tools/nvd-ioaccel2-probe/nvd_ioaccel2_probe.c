/* SPDX-License-Identifier: MIT */
#include <IOKit/IOKitLib.h>
#include <mach/mach_vm.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/sysctl.h>

/* Measured on 25G342. See docs/IOACCEL2-DESIGN.md and the
 * IOAccelShared{Create,Destroy}DeviceShmem helpers in IOAccelerator.framework. */
enum {
    SURFACE_CLIENT = 0,
    DEVICE_CLIENT = 5,
    SHARED_CLIENT = 6,
    QUEUE_CLIENT = 8,
    METAL_SURFACE_CLIENT = 0x20,
    GET_DEVICE_CONFIG = 0,
    GET_EVENT_MACHINE = 2,
    GET_DEVICE_INFO = 7,
    SET_API_PROPERTY = 9,
    QUEUE_INFO = 3,
    QUEUE_QOS = 4,
    CREATE_SHMEM = 7,
    DESTROY_SHMEM = 8,
    GET_SHARED_INFO = 9,
};

typedef struct {
    uint64_t address;
    uint32_t bytes;
    uint32_t id;
} shared_memory_reply;

typedef struct {
    uint64_t stamp_base;
    uint32_t parameters[3];
    int32_t stamp_count;
    char test_event[64];
    uint32_t offsets[128];
} event_machine_reply;

_Static_assert(sizeof(event_machine_reply) == 600, "IOAccel event-machine reply size");
_Static_assert(offsetof(event_machine_reply, offsets) == 0x58, "IOAccel stamp offsets");
_Static_assert(sizeof(shared_memory_reply) == 16, "IOAccel shared-memory reply size");
_Static_assert(offsetof(shared_memory_reply, bytes) == 8, "IOAccel shared-memory length offset");
_Static_assert(offsetof(shared_memory_reply, id) == 12, "IOAccel shared-memory identity offset");

static int report(const char *operation, kern_return_t result)
{
    fprintf(stderr, "FAIL: %s (0x%08x)\n", operation, (unsigned)result);
    return 1;
}

static kern_return_t read_struct(io_connect_t connection, uint32_t selector, void *out, size_t expected)
{
    size_t returned = expected;
    kern_return_t status = IOConnectCallStructMethod(connection, selector, NULL, 0, out, &returned);
    return status == KERN_SUCCESS && returned != expected ? kIOReturnBadMessageID : status;
}

static int check_device_client(io_connect_t connection)
{
    // MTLIOAccelDevice passes the "Metal" string to the IOAccel helper,
    // which sends it in a 16-byte field. SKC set_api_property returns the
    // boolean from IORegistryEntry::setProperty, so 1 is expected on 25G342.
    const char api_property[16] = "Metal";
    kern_return_t status = IOConnectCallStructMethod(connection, SET_API_PROPERTY,
        api_property, sizeof(api_property), NULL, NULL);
    if (status != 1)
        return report("set device API property", status);

    event_machine_reply event = {0};
    status = read_struct(connection, GET_EVENT_MACHINE, &event, sizeof(event));
    if (status != KERN_SUCCESS)
        return report("get event machine", status);
    if (!event.stamp_base || event.stamp_count != 1 || event.offsets[0] != 0 ||
        strncmp(event.test_event, "IOAccelDeviceTestEventFast", sizeof(event.test_event)))
        return report("validate event machine reply", kIOReturnBadArgument);

    uint32_t stamp = 0;
    mach_vm_size_t bytes = 0;
    status = mach_vm_read_overwrite(mach_task_self(), event.stamp_base, sizeof(stamp),
        (mach_vm_address_t)(uintptr_t)&stamp, &bytes);
    if (status != KERN_SUCCESS || bytes != sizeof(stamp))
        return report("read mapped event stamp", status != KERN_SUCCESS ? status : kIOReturnVMError);

    uint8_t config[64] = {0}, info[24] = {0};
    status = read_struct(connection, GET_DEVICE_CONFIG, config, sizeof(config));
    if (status != KERN_SUCCESS)
        return report("get device config", status);
    status = read_struct(connection, GET_DEVICE_INFO, info, sizeof(info));
    if (status != KERN_SUCCESS)
        return report("get device info", status);

    printf("PASS: NVDAccel2 type 5 Metal API property, device config/info and mapped event stamp (%u)\n", stamp);
    return 0;
}

static int check_queue_client(io_service_t service, io_connect_t connection, io_connect_t *shared)
{
    kern_return_t status = IOServiceOpen(service, mach_task_self(), SHARED_CLIENT, shared);
    if (status != KERN_SUCCESS)
        return report("open NVDAccel2 shared client for queue", status);

    // IOAccelCommandQueueCreateWithQoS links the shared client first.
    // In the 25G342 SKC, IOAccelCommandQueue::connectClient starts the queue.
    status = IOConnectAddClient(connection, *shared);
    if (status != KERN_SUCCESS)
        return report("attach NVDAccel2 shared client to queue", status);

    uint64_t info = 0;
    size_t size = sizeof(info);
    status = IOConnectCallStructMethod(connection, QUEUE_INFO, NULL, 0, &info, &size);
    if (status != KERN_SUCCESS)
        return report("get command queue info", status);
    if (size != sizeof(info) || !info)
        return report("validate command queue info", kIOReturnBadArgument);
    uint32_t qos = 0;
    status = IOConnectCallStructMethod(connection, QUEUE_QOS, &qos, sizeof(qos), NULL, NULL);
    if (status != KERN_SUCCESS)
        return report("set command queue QoS", status);
    printf("PASS: NVDAccel2 type 8 command queue info=0x%llx and QoS\n",
        (unsigned long long)info);
    return 0;
}

static int check_metal_surface_client(io_connect_t connection)
{
    // IOAccelSurfaceMTL::sSurfaceMethods on 25G342, selector 2.
    // Query only the new client's state. No shape or display flush is submitted.
    uint64_t state = UINT64_MAX;
    uint32_t count = 1;
    kern_return_t status = IOConnectCallScalarMethod(connection, 2, NULL, 0, &state, &count);
    if (status != KERN_SUCCESS)
        return report("get Metal surface state", status);
    if (count != 1 || state > UINT32_MAX)
        return report("validate Metal surface state", kIOReturnBadMessageID);
    printf("PASS: NVDAccel2 type 32 IOAccelSurfaceMTL open and state=0x%x\n", (unsigned)state);
    return 0;
}

static int check_surface_client(io_connect_t connection)
{
    // IOAccelSurface::sSurfaceMethods selector 2 is the common state query.
    // Opening the client and reading this state exercises the family type-0
    // factory without submitting a shape, backing, or display transaction.
    uint64_t state = UINT64_MAX;
    uint32_t count = 1;
    kern_return_t status = IOConnectCallScalarMethod(connection, 2, NULL, 0,
        &state, &count);
    if (status != KERN_SUCCESS)
        return report("get IOAccelSurface state", status);
    if (count != 1 || state > UINT32_MAX)
        return report("validate IOAccelSurface state", kIOReturnBadMessageID);
    printf("PASS: NVDAccel2 type 0 IOAccelSurface open and state=0x%x\n",
        (unsigned)state);
    return 0;
}

static kern_return_t check_memory(const shared_memory_reply *reply, uint32_t requested_size)
{
    if (requested_size < 2 || !reply->address || reply->bytes < requested_size ||
        reply->address > UINT64_MAX - reply->bytes)
        return kIOReturnBadArgument;

    // Use Mach VM APIs for this task so a malformed reply cannot cause a
    // direct pointer dereference. Check the start and end of the requested span.
    const uint8_t sentinels[2] = {0x3c, 0xa7};
    const mach_vm_address_t addresses[2] = {reply->address, reply->address + requested_size - 1};
    for (unsigned i = 0; i < 2; i++) {
        kern_return_t status = mach_vm_write(mach_task_self(), addresses[i],
            (vm_offset_t)(uintptr_t)&sentinels[i], 1);
        if (status != KERN_SUCCESS)
            return status;
    }
    for (unsigned i = 0; i < 2; i++) {
        uint8_t actual = 0;
        mach_vm_size_t copied = 0;
        kern_return_t status = mach_vm_read_overwrite(mach_task_self(), addresses[i], 1,
            (mach_vm_address_t)(uintptr_t)&actual, &copied);
        if (status != KERN_SUCCESS)
            return status;
        if (copied != 1 || actual != sentinels[i])
            return kIOReturnIOError;
    }
    return KERN_SUCCESS;
}

static int check_shared_client(io_connect_t connection)
{
    uint8_t info[16] = {0};
    size_t size = sizeof(info);
    kern_return_t status = IOConnectCallStructMethod(connection, GET_SHARED_INFO, NULL, 0, info, &size);
    if (status != KERN_SUCCESS)
        return report("get shared info", status);
    if (size != sizeof(info))
        return report("get shared info reply size", kIOReturnBadMessageID);

    const uint64_t requested_size = vm_page_size;
    shared_memory_reply reply = {0};
    size = sizeof(reply);
    status = IOConnectCallMethod(connection, CREATE_SHMEM, &requested_size, 1,
        NULL, 0, NULL, NULL, &reply, &size);
    if (status != KERN_SUCCESS)
        return report("allocate shared memory", status);
    if (size != sizeof(reply))
        return report("allocate shared memory reply size", kIOReturnBadArgument);

    kern_return_t memory_status = check_memory(&reply, (uint32_t)requested_size);
    uint64_t id = reply.id;
    status = IOConnectCallScalarMethod(connection, DESTROY_SHMEM, &id, 1, NULL, NULL);
    if (status != KERN_SUCCESS)
        return report("destroy shared memory", status);
    if (memory_status != KERN_SUCCESS)
        return report("read/write shared memory", memory_status);
    printf("PASS: NVDAccel2 type 6 shared info and %u-byte shared-memory allocation, read/write and destroy\n",
        reply.bytes);
    return 0;
}

static int check_local_mapping(void)
{
    mach_vm_address_t address = 0;
    kern_return_t status = mach_vm_allocate(mach_task_self(), &address, vm_page_size, VM_FLAGS_ANYWHERE);
    if (status != KERN_SUCCESS)
        return report("allocate local test page", status);
    shared_memory_reply reply = {address, (uint32_t)vm_page_size, 0};
    status = check_memory(&reply, (uint32_t)vm_page_size);
    kern_return_t deallocated = mach_vm_deallocate(mach_task_self(), address, vm_page_size);
    if (status != KERN_SUCCESS)
        return report("read/write local test page", status);
    if (deallocated != KERN_SUCCESS)
        return report("deallocate local test page", deallocated);
    if (check_memory(&reply, (uint32_t)vm_page_size) != KERN_INVALID_ADDRESS)
        return report("detect unmapped test page", kIOReturnIOError);
    puts("PASS: local Mach VM read/write and unmapped address rejection");
    return 0;
}

int main(int argc, char **argv)
{
    if (argc == 2 && !strcmp(argv[1], "--self-test"))
        return check_local_mapping();
    const bool probe_device = argc == 2 && !strcmp(argv[1], "--device");
    const bool probe_queue = argc == 2 && !strcmp(argv[1], "--queue");
    const bool probe_surface = argc == 2 && !strcmp(argv[1], "--surface");
    const bool probe_surface_mtl = argc == 2 && !strcmp(argv[1], "--surface-mtl");
    if (argc != 1 && !probe_device && !probe_queue && !probe_surface && !probe_surface_mtl) {
        fprintf(stderr, "Usage: %s [--self-test|--device|--queue|--surface|--surface-mtl]\n", argv[0]);
        return 2;
    }
    char build[32];
    size_t size = sizeof(build);
    if (sysctlbyname("kern.osversion", build, &size, NULL, 0) ||
        !size || size > sizeof(build) || build[size - 1] || strcmp(build, "25G342")) {
        fprintf(stderr, "SKIP: IOAccel2 probe requires macOS build 25G342\n");
        return 77;
    }
    io_service_t service = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("NVDAccel2"));
    if (!service) {
        fprintf(stderr, "SKIP: NVDAccel2 service is not registered\n");
        return 77;
    }
    io_connect_t connection = IO_OBJECT_NULL;
    kern_return_t status = IOServiceOpen(service, mach_task_self(),
        probe_device ? DEVICE_CLIENT : probe_queue ? QUEUE_CLIENT : probe_surface ? SURFACE_CLIENT : probe_surface_mtl ? METAL_SURFACE_CLIENT : SHARED_CLIENT, &connection);
    if (status != KERN_SUCCESS) {
        IOObjectRelease(service);
        return report(probe_device ? "open NVDAccel2 device client" :
            probe_queue ? "open NVDAccel2 command queue" :
            probe_surface ? "open NVDAccel2 surface" :
            probe_surface_mtl ? "open NVDAccel2 Metal surface" : "open NVDAccel2 shared client", status);
    }
    io_connect_t shared = IO_OBJECT_NULL;
    int result = probe_device ? check_device_client(connection) :
        probe_queue ? check_queue_client(service, connection, &shared) :
        probe_surface ? check_surface_client(connection) :
        probe_surface_mtl ? check_metal_surface_client(connection) : check_shared_client(connection);
    IOObjectRelease(service);
    status = IOServiceClose(connection);
    if (status != KERN_SUCCESS)
        result = report("close NVDAccel2 client", status);
    if (shared != IO_OBJECT_NULL) {
        status = IOServiceClose(shared);
        if (status != KERN_SUCCESS)
            result = report("close NVDAccel2 shared client for queue", status);
    }
    return result;
}
