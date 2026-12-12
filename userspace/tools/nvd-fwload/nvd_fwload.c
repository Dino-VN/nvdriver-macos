/* SPDX-License-Identifier: MIT
 *
 * nvd-fwload: Upload gsp_tu10x.bin to NVDCore via NVDUserClient selector 14
 * (StageFirmware) when macOS AuxKC restricted lookup table blocks
 * OSKextRequestResource for unsigned/ad-hoc kexts.
 *
 * Usage:
 *   sudo nvd-fwload [--level N] [path/to/gsp_tu10x.bin]
 *   Default firmware path:
 *     /Library/Extensions/NVDCore.kext/Contents/Resources/gsp_tu10x.bin
 *   Default level: 0 (uses nvdbringup boot-arg, or 9 if boot-arg is 0).
 */

#include <CoreFoundation/CoreFoundation.h>
#include <IOKit/IOKitLib.h>

#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static const char *kDefaultFirmwarePath =
    "/Library/Extensions/NVDCore.kext/Contents/Resources/gsp_tu10x.bin";
static const uint32_t kSelectorStageFirmware = 14;
static const size_t kChunkBytes = 1024 * 1024; /* 1 MiB per IOConnectCallMethod */
static const uint64_t kMaxFirmwareBytes = 64ULL << 20;

static void usage(const char *prog) {
    fprintf(stderr,
            "Usage: %s [--level 1..9] [--dry-run] [path/to/gsp_tu10x.bin]\n"
            "  Default path: %s\n",
            prog, kDefaultFirmwarePath);
}

int main(int argc, char **argv) {
    const char *fwPath = kDefaultFirmwarePath;
    uint64_t level = 0;
    int dryRun = 0;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "-h") == 0 || strcmp(argv[i], "--help") == 0) {
            usage(argv[0]);
            return 0;
        } else if (strcmp(argv[i], "--dry-run") == 0) {
            dryRun = 1;
        } else if (strcmp(argv[i], "--level") == 0 && i + 1 < argc) {
            char *end = NULL;
            unsigned long v = strtoul(argv[++i], &end, 10);
            if (!end || *end != '\0' || v > 9) {
                fprintf(stderr, "error: --level must be 0..9\n");
                return 2;
            }
            level = (uint64_t)v;
        } else if (argv[i][0] == '-') {
            fprintf(stderr, "error: unknown option '%s'\n", argv[i]);
            usage(argv[0]);
            return 2;
        } else {
            fwPath = argv[i];
        }
    }

    int fd = open(fwPath, O_RDONLY);
    if (fd < 0) {
        fprintf(stderr, "error: open('%s') failed: %s\n", fwPath, strerror(errno));
        return 1;
    }

    struct stat st;
    if (fstat(fd, &st) != 0) {
        fprintf(stderr, "error: fstat('%s') failed: %s\n", fwPath, strerror(errno));
        close(fd);
        return 1;
    }
    if (st.st_size <= 0 || (uint64_t)st.st_size > kMaxFirmwareBytes) {
        fprintf(stderr, "error: invalid firmware size %lld bytes\n", (long long)st.st_size);
        close(fd);
        return 1;
    }

    const size_t totalSize = (size_t)st.st_size;
    uint8_t *buf = (uint8_t *)malloc(totalSize);
    if (!buf) {
        fprintf(stderr, "error: malloc(%zu) failed\n", totalSize);
        close(fd);
        return 1;
    }

    size_t got = 0;
    while (got < totalSize) {
        ssize_t n = read(fd, buf + got, totalSize - got);
        if (n < 0) {
            if (errno == EINTR) continue;
            fprintf(stderr, "error: read('%s') failed: %s\n", fwPath, strerror(errno));
            free(buf);
            close(fd);
            return 1;
        }
        if (n == 0) break;
        got += (size_t)n;
    }
    close(fd);

    if (got != totalSize) {
        fprintf(stderr, "error: short read (%zu / %zu bytes)\n", got, totalSize);
        free(buf);
        return 1;
    }

    /* Quick ELF magic sanity check (gsp_tu10x.bin is an ELF64 container). */
    if (totalSize < 64 || memcmp(buf, "\x7f""ELF", 4) != 0) {
        fprintf(stderr, "error: '%s' does not start with ELF magic\n", fwPath);
        free(buf);
        return 1;
    }

    if (dryRun) {
        printf("nvd-fwload: dry-run OK (%s, %zu bytes, %zu chunks, level=%llu)\n",
               fwPath, totalSize, (totalSize + kChunkBytes - 1) / kChunkBytes,
               (unsigned long long)level);
        free(buf);
        return 0;
    }

    CFMutableDictionaryRef matching = IOServiceMatching("NVDCore");
    if (!matching) {
        fprintf(stderr, "error: IOServiceMatching(\"NVDCore\") failed\n");
        free(buf);
        return 1;
    }

    io_service_t service = IOServiceGetMatchingService(kIOMainPortDefault, matching);
    if (service == IO_OBJECT_NULL) {
        fprintf(stderr, "error: NVDCore service not found in IORegistry\n");
        free(buf);
        return 1;
    }

    io_connect_t conn = IO_OBJECT_NULL;
    kern_return_t kr = IOServiceOpen(service, mach_task_self(), 0, &conn);
    IOObjectRelease(service);
    if (kr != KERN_SUCCESS) {
        fprintf(stderr, "error: IOServiceOpen(NVDCore) failed: 0x%08x\n", kr);
        free(buf);
        return 1;
    }

    size_t offset = 0;
    size_t chunks = 0;
    while (offset < totalSize) {
        size_t len = totalSize - offset;
        if (len > kChunkBytes) len = kChunkBytes;

        uint64_t scalars[3] = {
            (uint64_t)totalSize,
            (uint64_t)offset,
            level,
        };
        kr = IOConnectCallMethod(conn,
                                 kSelectorStageFirmware,
                                 scalars, 3,
                                 buf + offset, len,
                                 NULL, NULL,
                                 NULL, NULL);
        if (kr != KERN_SUCCESS) {
            fprintf(stderr,
                    "error: StageFirmware failed at offset %zu/%zu: 0x%08x%s\n",
                    offset, totalSize, kr,
                    kr == kIOReturnNotPrivileged ? " (run with sudo)" :
                    kr == kIOReturnBusy ? " (GSP already running or boot in progress)" : "");
            IOServiceClose(conn);
            free(buf);
            return 1;
        }
        offset += len;
        chunks++;
    }

    IOServiceClose(conn);
    free(buf);
    printf("nvd-fwload: staged %zu bytes in %zu chunks (level=%llu); "
           "check kernel log for GSP bring-up.\n",
           totalSize, chunks, (unsigned long long)level);
    return 0;
}
