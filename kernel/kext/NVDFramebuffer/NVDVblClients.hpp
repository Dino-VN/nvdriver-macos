// SPDX-License-Identifier: MIT
#pragma once

#include <stdint.h>

// The SDK IOFramebuffer.h specifies opaque interrupt references. Give each
// registration a fresh token so a stale reference cannot disable its successor.
// The framebuffer serializes every operation here under fLock. Only the timer
// workloop invokes a callback, and it drops fLock for the invocation.
template <class Proc, class Target>
class NVDVblClients {
public:
    struct Callback {
        Proc proc;
        Target target;
        void *ref;
    };
    static constexpr unsigned count = 2; // IOFramebuffer and IOAccelDisplayPipe

    void *install(Proc proc, Target target, void *ref) {
        for (auto &slot : slots) {
            if (!slot.token && !slot.running && proc) {
                // Odd cookies cannot alias the aligned connection interrupt slot.
                if (lastToken > UINTPTR_MAX - 2) return nullptr;
                lastToken += 2;
                slot.token = reinterpret_cast<void *>(lastToken);
                slot.callback = {proc, target, ref};
                return slot.token;
            }
        }
        return nullptr;
    }

    bool setEnabled(void *token, bool enabled) {
        for (auto &slot : slots) {
            if (token && token == slot.token) {
                slot.enabled = enabled;
                return true;
            }
        }
        return false;
    }

    bool active() const {
        for (const auto &slot : slots) {
            if (slot.enabled) return true;
        }
        return false;
    }

    void *pending(unsigned i) const {
        return slots[i].enabled ? slots[i].token : nullptr;
    }

    bool begin(unsigned i, void *token, void *thread, Callback &callback) {
        auto &slot = slots[i];
        if (!token || token != pending(i) || slot.running) return false;
        callback = slot.callback;
        slot.running = token;
        slot.thread = thread;
        return true;
    }

    void finish(unsigned i) {
        slots[i].running = nullptr;
        slots[i].thread = nullptr;
    }

    bool remove(void *token) {
        for (auto &slot : slots) {
            if (token && slot.token == token) {
                slot.enabled = false;
                slot.token = nullptr;
                slot.callback = {};
                return true;
            }
        }
        return false;
    }

    // A callback may unregister itself. Its slot remains reserved until
    // finish(), so a different registration cannot inherit an in-flight call.
    bool mustDrain(void *token, void *thread) const {
        for (const auto &slot : slots) {
            if (token && slot.running == token) return slot.thread != thread;
        }
        return false;
    }

private:
    struct Slot {
        Callback callback;
        void *token;
        void *running;
        void *thread;
        bool enabled;
    };
    Slot slots[count] = {};
    uintptr_t lastToken = 1;
};
