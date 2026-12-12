/* Copyright © 2022 Collabora Ltd. and Red Hat Inc.
 * SPDX-License-Identifier: MIT
 *
 * Fixed SM75 helper-invocation initialization, adapted from Mesa
 * nvk_cmd_draw.c::{mme_set_priv_reg,nvk_push_draw_state_init}.
 * The public C597 firmware method performs the masked context-register write;
 * this code never accesses BAR0 or exposes arbitrary register writes to Metal.
 */
#include "nvd_pushbuf.h"
#include <stdlib.h>
#include <string.h>
#include "nouveau/mme/mme_builder.h"
#include "nouveau/mme/mme_sim.h"
#include "nouveau/headers/nvidia/classes/clc597.h"

static const struct nv_device_info device = {.sm = 75, .chipset = 0x166, .cls_eng3d = TURING_A};
static const uint32_t helper_params[3] = {0, 1U << 3, 0x419ba4};

static uint32_t *build_helper(size_t *size) {
    struct mme_builder b;
    mme_builder_init(&b, &device);
    struct mme_value value = mme_load(&b), mask = mme_load(&b), reg = mme_load(&b);
    mme_mthd(&b, NVC597_WAIT_FOR_IDLE); mme_emit(&b, mme_zero());
    mme_mthd(&b, NVC597_SET_MME_SHADOW_SCRATCH(0));
    mme_emit(&b, mme_zero()); mme_emit(&b, value); mme_emit(&b, mask);
    mme_mthd(&b, NVC597_SET_FALCON04); mme_emit(&b, reg);
    struct mme_value ready = mme_mov(&b, mme_zero());
    mme_while(&b, ine, ready, mme_imm(1)) {
        mme_state_to(&b, ready, NVC597_SET_MME_SHADOW_SCRATCH(0));
        mme_mthd(&b, NVC597_NO_OPERATION); mme_emit(&b, mme_zero());
    }
    return mme_builder_finish(&b, size);
}

bool nvd_pushbuf_emit_3d_helper_init(nvd_pushbuf_t *pb) {
    size_t size = 0;
    uint32_t *code = build_helper(&size);
    if (!code || !size || size % 4 || size / 4 >= NVD_PB_MAX_COUNT) { free(code); return false; }
    size_t count = size / 4;
    uint32_t *upload = malloc(size + 4);
    if (!upload) { free(code); return false; }
    upload[0] = 0; memcpy(upload + 1, code, size);
    bool ok = nvd_pushbuf_mthd1(pb, 0, NVC597_SET_OBJECT, TURING_A) &&
        nvd_pushbuf_mthd1(pb, 0, NVC597_SET_MME_DATA_FIFO_CONFIG,
            NVC597_SET_MME_DATA_FIFO_CONFIG_FIFO_SIZE_SIZE_4KB) &&
        nvd_pushbuf_mthd1(pb, 0, NVC597_LOAD_MME_START_ADDRESS_RAM_POINTER, 0) &&
        nvd_pushbuf_mthd1(pb, 0, NVC597_LOAD_MME_START_ADDRESS_RAM, 0) &&
        nvd_pushbuf_one_inc(pb, 0, NVC597_LOAD_MME_INSTRUCTION_RAM_POINTER, upload, (uint16_t)(count + 1)) &&
        nvd_pushbuf_one_inc(pb, 0, NVC597_CALL_MME_MACRO(0), helper_params, 3);
    free(upload); free(code);
    return ok;
}

/* The simulator must see the exact firmware mailbox transaction and observe
 * its acknowledgment before the macro exits. No hardware access. */
typedef struct { unsigned loaded, emitted; uint32_t scratch[3]; bool valid, called; } helper_sim_t;
static uint32_t sim_load(void *ctx) {
    helper_sim_t *s = ctx;
    if (s->loaded >= 3) { s->valid = false; return 0; }
    return helper_params[s->loaded++];
}
static uint32_t sim_state(void *ctx, uint16_t addr) {
    helper_sim_t *s = ctx;
    if (addr != NVC597_SET_MME_SHADOW_SCRATCH(0)) { s->valid = false; return 1; }
    return s->scratch[0];
}
static void sim_method(void *ctx, uint16_t addr, uint32_t data) {
    helper_sim_t *s = ctx; s->emitted++;
    if (addr == NVC597_WAIT_FOR_IDLE || addr == NVC597_NO_OPERATION) {
        if (data) s->valid = false;
    } else if (addr >= NVC597_SET_MME_SHADOW_SCRATCH(0) && addr <= NVC597_SET_MME_SHADOW_SCRATCH(2)) {
        s->scratch[(addr - NVC597_SET_MME_SHADOW_SCRATCH(0)) / 4] = data;
    } else if (addr == NVC597_SET_FALCON04) {
        s->valid = s->valid && !s->scratch[0] && !s->scratch[1] &&
            s->scratch[2] == helper_params[1] && data == helper_params[2];
        s->called = true; s->scratch[0] = 1;
    } else s->valid = false;
}
bool nvd_mme_helper_self_test(void) {
    size_t size = 0; uint32_t *code = build_helper(&size);
    if (!code || !size) { free(code); return false; }
    helper_sim_t sim = {.valid = true};
    const struct mme_sim_state_ops ops = {.load = sim_load, .state = sim_state, .mthd = sim_method};
    mme_sim_core(&device, size, code, &ops, &sim);
    free(code);
    return sim.valid && sim.loaded == 3 && sim.called && sim.scratch[0] == 1 && sim.emitted >= 5;
}
