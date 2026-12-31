// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

/* Lifetime tests for the callback registry of the CoreAudio shim: callbacks carrying an old
 * generation leave a reused registration untouched, active callbacks block close and new
 * reservations, saturation latches a fault for its own generation only, reservation fails
 * once generations run out, and a registration whose device is gone closes.
 * A standalone macOS program; it includes the shim source to reach its static functions. */
#include <AudioToolbox/AudioToolbox.h>
#include <CoreAudio/CoreAudio.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "../native/coreaudio_shim.c"

#define CHECK(condition)                                                        \
    do {                                                                        \
        if (!(condition)) {                                                     \
            fprintf(stderr, "CHECK failed at %s:%d: %s\n", __FILE__,          \
                    __LINE__, #condition);                                    \
            return 1;                                                           \
        }                                                                       \
    } while (0)

static void reset_registry(void) {
    registry_pointer = NULL;
    atomic_store_explicit(&registry_gate, REG_CLOSED, memory_order_release);
    atomic_store_explicit(&fault_generation, 0, memory_order_release);
}

static player_ca *make_registration(void) {
    player_ca *registration = calloc(1, sizeof(*registration));
    if (!registration) {
        fprintf(stderr, "calloc failed\n");
        return NULL;
    }
    if (registry_reserve(registration) != 0 || registry_activate(registration) != 0) {
        fprintf(stderr, "synthetic registration failed\n");
        free(registration);
        return NULL;
    }
    return registration;
}

static int close_and_release(player_ca *registration) {
    CHECK(player_ca_close(registration) == 0);
    CHECK(registry_drained(registration));
    CHECK(player_ca_release(registration) == 0);
    return 0;
}

static int old_callbacks_do_not_touch_reused_registration(void) {
    reset_registry();
    player_ca *old = make_registration();
    CHECK(old != NULL);
    const uintptr_t old_generation = old->generation;
    CHECK(close_and_release(old) == 0);

    player_ca *current = make_registration();
    CHECK(current != NULL);
    CHECK(current->generation == old_generation + 1);
    const uintptr_t current_generation = current->generation;

    AudioBufferList output = {0};
    uint8_t bytes[16];
    memset(bytes, 0xa5, sizeof(bytes));
    output.mNumberBuffers = 1;
    output.mBuffers[0].mNumberChannels = 2;
    output.mBuffers[0].mDataByteSize = sizeof(bytes);
    output.mBuffers[0].mData = bytes;
    AudioUnitRenderActionFlags flags = 0;
    AudioTimeStamp timestamp = {0};
    CHECK(changed(kAudioObjectSystemObject, 0, NULL,
                  (void *)(uintptr_t)old_generation) == noErr);
    CHECK(render_unit((void *)(uintptr_t)old_generation, &flags, &timestamp, 0, 1,
                      &output) == kAudio_ParamError);
    /* A stale unit render ends in silence; a stale IOProc leaves its buffer untouched. */
    for (size_t index = 0; index < sizeof(bytes); ++index) {
        CHECK(bytes[index] == 0);
    }
    memset(bytes, 0xa5, sizeof(bytes));
    CHECK(render_device(kAudioObjectSystemObject, &timestamp, NULL, NULL, &output,
                        &timestamp, (void *)(uintptr_t)old_generation) == noErr);
    for (size_t index = 0; index < sizeof(bytes); ++index) {
        CHECK(bytes[index] == 0xa5);
    }
    CHECK(atomic_load_explicit(&fault_generation, memory_order_acquire) == 0);
    CHECK(!registry_faulted(current));
    CHECK(registry_acquire(current_generation) == current);
    registry_leave();
    CHECK(close_and_release(current) == 0);
    return 0;
}

static int active_entries_block_close_and_reservation(void) {
    reset_registry();
    player_ca *registration = make_registration();
    CHECK(registration != NULL);
    const uintptr_t generation = registration->generation;
    CHECK(registry_acquire(generation) == registration);

    player_ca *busy = calloc(1, sizeof(*busy));
    CHECK(busy != NULL);
    CHECK(registry_reserve(busy) == PLAYER_CA_BUSY);
    free(busy);

    CHECK(player_ca_close(registration) == -1);
    CHECK(!registry_drained(registration));
    CHECK(player_ca_release(registration) == -1);
    registry_leave();
    CHECK(registry_drained(registration));
    CHECK(player_ca_close(registration) == 0);
    CHECK(player_ca_release(registration) == 0);
    return 0;
}

static int saturation_fault_highwater_and_generation_exhaustion(void) {
    reset_registry();
    player_ca *registration = make_registration();
    CHECK(registration != NULL);
    const uintptr_t generation = registration->generation;
    const unsigned active_capacity = (unsigned)(REG_ACTIVE_MASK / REG_ENTRY);
    for (unsigned index = 0; index < active_capacity; ++index) {
        CHECK(registry_acquire(generation) == registration);
    }
    CHECK(registry_acquire(generation) == NULL);
    CHECK(registry_faulted(registration));
    CHECK(atomic_load_explicit(&fault_generation, memory_order_acquire) == generation);
    CHECK(player_ca_close(registration) == -1);
    for (unsigned index = 0; index < active_capacity; ++index) {
        registry_leave();
    }
    CHECK(registry_drained(registration));
    CHECK(player_ca_close(registration) == 0);
    CHECK(player_ca_release(registration) == 0);

    player_ca *next = make_registration();
    CHECK(next != NULL);
    const uintptr_t next_generation = next->generation;
    CHECK(next_generation == generation + 1);
    CHECK(!registry_faulted(next));
    CHECK(atomic_load_explicit(&fault_generation, memory_order_acquire) == generation);

    uint8_t bytes[16];
    memset(bytes, 0x5a, sizeof(bytes));
    AudioBufferList output = {0};
    output.mNumberBuffers = 1;
    output.mBuffers[0].mNumberChannels = 2;
    output.mBuffers[0].mDataByteSize = sizeof(bytes);
    output.mBuffers[0].mData = bytes;
    AudioTimeStamp timestamp = {0};
    CHECK(changed(kAudioObjectSystemObject, 0, NULL,
                  (void *)(uintptr_t)generation) == noErr);
    CHECK(!registry_faulted(next));

    latch_fault(next_generation);
    CHECK(registry_faulted(next));
    CHECK(atomic_load_explicit(&fault_generation, memory_order_acquire) == next_generation);
    latch_fault(generation);
    CHECK(atomic_load_explicit(&fault_generation, memory_order_acquire) == next_generation);
    CHECK(changed(kAudioObjectSystemObject, 0, NULL,
                  (void *)(uintptr_t)generation) == noErr);
    CHECK(render_device(kAudioObjectSystemObject, &timestamp, NULL, NULL, &output,
                        &timestamp, (void *)(uintptr_t)generation) == noErr);
    CHECK(atomic_load_explicit(&fault_generation, memory_order_acquire) == next_generation);
    for (size_t index = 0; index < sizeof(bytes); ++index) {
        CHECK(bytes[index] == 0x5a);
    }
    CHECK(player_ca_close(next) == 0);
    CHECK(player_ca_release(next) == 0);

    atomic_store_explicit(
        &registry_gate,
        (REG_GENERATION_MAX << REG_GENERATION_SHIFT) | REG_CLOSED,
        memory_order_release);
    player_ca *exhausted = calloc(1, sizeof(*exhausted));
    CHECK(exhausted != NULL);
    CHECK(registry_reserve(exhausted) == -1);
    free(exhausted);
    reset_registry();
    return 0;
}

/* Every step that undoes the open meets a device object that no longer exists. */
static int a_device_that_is_gone_closes(void) {
    reset_registry();
    player_ca *registration = make_registration();
    CHECK(registration != NULL);
    registration->device = registration->stream = 0x7ffffff0;
    registration->proc = render_device;
    registration->started = registration->listener = registration->stream_listener = 1;
    registration->changed_format = registration->changed_rate = registration->hog = 1;
    CHECK(close_and_release(registration) == 0);
    return 0;
}

int main(void) {
    CHECK(old_callbacks_do_not_touch_reused_registration() == 0);
    CHECK(active_entries_block_close_and_reservation() == 0);
    CHECK(saturation_fault_highwater_and_generation_exhaustion() == 0);
    CHECK(a_device_that_is_gone_closes() == 0);
    puts("coreaudio dispatch lifetime tests: PASS");
    return 0;
}
