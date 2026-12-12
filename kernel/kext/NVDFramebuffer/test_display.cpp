// SPDX-License-Identifier: MIT
// Offline only. Exercises the production VBL client and pipe layout helpers.
#include "NVDVblClients.hpp"
#include "../NVDAccel2/NVDDisplayPipe.hpp"

#include <cassert>
#include <cstdio>
#include <cstring>

namespace {

void onTick(unsigned *counter, void *ref) {
    assert(ref == counter);
    ++*counter;
}

void checkVbl() {
    NVDVblClients<decltype(&onTick), unsigned *> clients;
    decltype(clients)::Callback callback = {};
    unsigned fb = 0, pipe = 0;
    void *a = clients.install(onTick, &fb, &fb);
    void *b = clients.install(onTick, &pipe, &pipe);
    assert(a && b && a != b && !clients.active());
    assert(!clients.install(onTick, &pipe, &pipe));
    assert(clients.setEnabled(a, true) && clients.setEnabled(b, true));
    assert(clients.active());
    int timer, other;
    for (unsigned i = 0; i < clients.count; ++i) {
        assert(clients.begin(i, clients.pending(i), &timer, callback));
        callback.proc(callback.target, callback.ref);
        clients.finish(i);
    }
    assert(fb == 1 && pipe == 1);

    // Disabling or unregistering the framebuffer leaves the pipe armed.
    assert(clients.setEnabled(a, false) && clients.active());
    assert(!clients.begin(0, a, &timer, callback));
    assert(clients.remove(a) && clients.active());
    assert(clients.begin(1, b, &timer, callback));
    callback.proc(callback.target, callback.ref);
    assert(pipe == 2);
    // Callback unregisters itself. Another thread would have to wait.
    assert(clients.remove(b) && !clients.active());
    assert(!clients.mustDrain(b, &timer) && clients.mustDrain(b, &other));
    void *nextA = clients.install(onTick, &fb, &fb);
    assert(nextA && nextA != a && !clients.install(onTick, &pipe, &pipe));
    clients.finish(1);
    assert(!clients.mustDrain(b, &other));

    // A pending callback cannot be redirected to a replacement consumer.
    void *nextB = clients.install(onTick, &pipe, &pipe);
    assert(nextB && nextB != b && clients.setEnabled(nextB, true));
    assert(!clients.setEnabled(b, true) && !clients.remove(b));
    assert(!clients.begin(1, b, &timer, callback));
    assert(clients.begin(1, nextB, &timer, callback));
    clients.finish(1);
    assert(clients.remove(nextA) && clients.remove(nextB) && !clients.active());
}

void checkLayout() {
    using namespace nvdpipe;
    for (uint32_t n = 1; n <= 65535; ++n) {
        float f = static_cast<float>(n);
        uint32_t bits = 0;
        std::memcpy(&bits, &f, sizeof(bits));
        assert(dimensionBits(n) == bits);
    }
    RectBits rect = {0, 0, dimensionBits(1920), dimensionBits(1080)};
    assert(fullFrame(rect, 1920, 1080));
    assert(!fullFrame(rect, 1920, 720));
    assert(!fullFrame(rect, 0, 1080));
    assert(!fullFrame(rect, 65536, 1080));
    rect.x = 1;
    assert(!fullFrame(rect, 1920, 1080));

    uint64_t span = 0;
    assert(visibleSpan(1920, 1080, 8192, 8192 * 1080, span));
    assert(span == 8192 * 1079 + 7680);
    assert(!visibleSpan(1920, 1080, 8192, span - 1, span));
    assert(!visibleSpan(1920, 1080, 7676, UINT64_MAX, span));
    assert(!visibleSpan(1920, 1080, UINT64_MAX, UINT64_MAX, span));
    assert(!visibleSpan(1920, 0, 8192, UINT64_MAX, span));
    assert(!visibleSpan(0, 1080, 8192, UINT64_MAX, span));
    assert(!visibleSpan(1, 1, 5, 5, span));
    assert(visibleSpan(1, 1, 8, 4, span) && span == 4);

    const uint8_t src[] = {1,2,3,4, 0,0,0,0, 5,6,7,8};
    uint8_t dst[18];
    std::memset(dst, 0xaa, sizeof(dst));
    assert(!copyRows(1, 2, src, 8, 11, dst + 1, 12, 16));
    assert(!copyRows(1, 2, src, 8, 12, dst + 1, 12, 15));
    for (auto byte : dst) assert(byte == 0xaa);
    assert(copyRows(1, 2, src, 8, 12, dst + 1, 12, 16));
    assert(!std::memcmp(dst + 1, src, 4));
    assert(!std::memcmp(dst + 13, src + 8, 4));
    for (unsigned i = 5; i < 13; ++i) assert(dst[i] == 0xaa);
    assert(dst[0] == 0xaa && dst[17] == 0xaa);
}

} // namespace

int main() {
    checkVbl();
    checkLayout();
    std::puts("PASS: dual VBL clients, in-flight retirement, full-frame geometry and row spans");
}
