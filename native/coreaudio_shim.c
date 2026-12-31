// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

/* C layer of the CoreAudio output (src/output/coreaudio_sys.rs): device
   queries, an output stream whose render callback calls into Rust, and device
   volume. Built against the Apple headers, so every CoreAudio layout comes
   from them. */
#include <AudioToolbox/AudioToolbox.h>
#include <CoreAudio/CoreAudio.h>
#include <CoreFoundation/CoreFoundation.h>
#include <mach/mach_time.h>
#include <math.h>
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <stdatomic.h>
#include <TargetConditionals.h>
#if !defined(__APPLE__) || !TARGET_OS_OSX
#error "CoreAudio dispatch requires macOS"
#endif
_Static_assert(ATOMIC_INT_LOCK_FREE == 2, "CoreAudio callbacks require lock-free flags");
_Static_assert(ATOMIC_LLONG_LOCK_FREE == 2, "CoreAudio dispatch requires lock-free atomic64");
_Static_assert(sizeof(uint64_t) == 8 && sizeof(uintptr_t) == 8, "64-bit cookies required");
_Static_assert(_Alignof(_Atomic(uint64_t)) >= 8, "natural atomic64 alignment required");

typedef struct { uint32_t element, mute; double minimum, maximum; } player_db;
typedef struct { double rate; uint32_t format_id, flags, bytes_per_frame, channels, bits; } player_format;
typedef struct {
    uint32_t device, maximum_frames, volume_kind, representation;
    double virtual_rate, physical_rate, latency;
    player_db volume[2];
    player_format virtual_format, physical_format;
} player_opened;
typedef int (*player_render)(void *, void *, size_t, void *, size_t, uint32_t, uint32_t, uint64_t, uint64_t);
typedef struct {
    AudioDeviceID device;
    AudioStreamID stream;
    AudioUnit unit;
    AudioDeviceIOProcID proc;
    AudioStreamBasicDescription format;
    AudioStreamBasicDescription qualified_virtual, qualified_physical;
    AudioStreamBasicDescription old_physical;
    double old_rate;
    int changed_rate, changed_format, hog, started, listener;
    int initialized, callback_installed, stream_listener;
    int exclusive;
    mach_timebase_info_data_t timebase;
    player_render render;
    void *context;
    _Atomic uint32_t flags; /* 1 configuration changed, 2 render fault, 4 IO stopped abnormally, 8 latency changed */
    uintptr_t generation;
    int cleaned;
    uint32_t maximum;
} player_ca;

/* One process-wide registration slot for the open stream. registry_gate holds,
   from the low bits: closed:1, reserved:1, active entries:16, generation:46
   (never wraps). The owner writes registry_pointer only while closed with no
   entry. A callback must win a CAS on its own generation before reading the
   pointer, so a callback that arrives after unregister, however late, finds
   the slot closed or reused and touches no freed memory. */
#define REG_CLOSED UINT64_C(1)
#define REG_RESERVED UINT64_C(2)
#define REG_ENTRY UINT64_C(4)
#define REG_ACTIVE_MASK (UINT64_C(65535) << 2)
#define REG_GENERATION_SHIFT 18
#define REG_GENERATION_MAX ((UINT64_C(1) << 46) - 1)
#define PLAYER_CA_BUSY (-2) /* open result: nothing was acquired */
#define PLAYER_CA_RECONFIGURED 1 /* poll result: the device configuration changed */
#define PLAYER_CA_LATENCY 2 /* poll result: the latency changed, the stream goes on */
#define PLAYER_CA_OTHER_RATE (-3) /* open result: the device runs at another nominal rate, in out->physical_rate */
static _Alignas(8) _Atomic(uint64_t) registry_gate = REG_CLOSED;
static _Alignas(8) _Atomic(uint64_t) fault_generation;
static player_ca *registry_pointer;

/* Records a fault of `generation` as an atomic unsigned max, also when no
   entry was acquired. The value only grows, so a late fault of generation G
   never overwrites a fault of G+1. The compare-exchange loop is lock-free on
   every Mac, Intel and Apple Silicon alike. */
static void latch_fault(uint64_t generation) {
    uint64_t previous = atomic_load_explicit(&fault_generation, memory_order_acquire);
    while (previous < generation &&
           !atomic_compare_exchange_weak_explicit(&fault_generation, &previous, generation,
               memory_order_acq_rel, memory_order_acquire)) {
    }
}
static int registry_eligible(uint64_t state, uintptr_t generation) {
    return generation && generation <= REG_GENERATION_MAX &&
        (state >> REG_GENERATION_SHIFT) == generation &&
        (state & (REG_CLOSED | REG_RESERVED)) == REG_RESERVED;
}
static player_ca *registry_acquire(uintptr_t generation) {
    uint64_t state = atomic_load_explicit(&registry_gate, memory_order_acquire);
    for (unsigned attempt = 0; attempt < 4; ++attempt) {
        if (!registry_eligible(state, generation)) return NULL;
        if ((state & REG_ACTIVE_MASK) == REG_ACTIVE_MASK) {
            latch_fault(generation); return NULL;
        }
        if (atomic_compare_exchange_strong_explicit(&registry_gate, &state, state + REG_ENTRY,
                memory_order_acq_rel, memory_order_acquire)) return registry_pointer;
    }
    if (registry_eligible(state, generation)) latch_fault(generation);
    return NULL;
}
static void registry_leave(void) {
    /* Last operation involving the registration. No pointer use after this:
       owner may reclaim it immediately upon observing closed + zero entries. */
    atomic_fetch_sub_explicit(&registry_gate, REG_ENTRY, memory_order_release);
}
static int registry_reserve(player_ca *s) {
    uint64_t state = atomic_load_explicit(&registry_gate, memory_order_acquire);
    for (unsigned attempt = 0; attempt < 4; ++attempt) {
        uint64_t generation = state >> REG_GENERATION_SHIFT;
        if ((state & (REG_CLOSED | REG_RESERVED | REG_ACTIVE_MASK)) != REG_CLOSED) return PLAYER_CA_BUSY;
        if (generation == REG_GENERATION_MAX) return -1;
        uint64_t next = ((generation + 1) << REG_GENERATION_SHIFT) | REG_CLOSED | REG_RESERVED;
        if (atomic_compare_exchange_strong_explicit(&registry_gate, &state, next,
                memory_order_acq_rel, memory_order_acquire)) {
            s->generation = generation + 1;
            registry_pointer = s;
            return 0;
        }
    }
    return PLAYER_CA_BUSY; /* still contended: nothing was acquired */
}
static uint64_t registry_closed_state(const player_ca *s) {
    return ((uint64_t)s->generation << REG_GENERATION_SHIFT) | REG_CLOSED | REG_RESERVED;
}
static int registry_activate(const player_ca *s) {
    uint64_t state = registry_closed_state(s);
    return atomic_compare_exchange_strong_explicit(&registry_gate, &state, state & ~REG_CLOSED,
        memory_order_release, memory_order_relaxed) ? 0 : -1;
}
static int registry_close(const player_ca *s) {
    uint64_t state = atomic_load_explicit(&registry_gate, memory_order_acquire);
    if ((state >> REG_GENERATION_SHIFT) != s->generation || !(state & REG_RESERVED)) return -1;
    /* Sole owner holds RESERVED until final release: cannot close a new slot. */
    atomic_fetch_or_explicit(&registry_gate, REG_CLOSED, memory_order_acq_rel);
    return 0;
}
static int registry_drained(const player_ca *s) {
    return atomic_load_explicit(&registry_gate, memory_order_acquire) == registry_closed_state(s);
}
static int registry_faulted(const player_ca *s) {
    return atomic_load_explicit(&fault_generation, memory_order_acquire) == s->generation;
}

static AudioObjectPropertyAddress address(AudioObjectPropertySelector selector, UInt32 element) {
    AudioObjectPropertyScope scope = kAudioObjectPropertyScopeOutput;
    switch (selector) {
        case kAudioStreamPropertyPhysicalFormat: case kAudioStreamPropertyVirtualFormat:
        case kAudioDevicePropertyDeviceUID: case kAudioDevicePropertyDeviceIsAlive:
        case kAudioDevicePropertyHogMode: case kAudioDevicePropertyNominalSampleRate:
        case kAudioDevicePropertyAvailableNominalSampleRates:
        case kAudioDevicePropertyBufferFrameSize: case kAudioDevicePropertyUsesVariableBufferFrameSizes:
            scope = kAudioObjectPropertyScopeGlobal; break;
        default: break;
    }
    AudioObjectPropertyAddress a = { selector, scope, element }; return a;
}
static OSStatus get(AudioObjectID object, AudioObjectPropertySelector selector, UInt32 element, UInt32 size, void *value) {
    AudioObjectPropertyAddress a = address(selector, element);
    return AudioObjectGetPropertyData(object, &a, 0, NULL, &size, value);
}
static OSStatus set(AudioObjectID object, AudioObjectPropertySelector selector, UInt32 element, UInt32 size, const void *value) {
    AudioObjectPropertyAddress a = address(selector, element);
    return AudioObjectSetPropertyData(object, &a, 0, NULL, size, value);
}
static int writable(AudioObjectID object, AudioObjectPropertySelector selector, UInt32 element) {
    AudioObjectPropertyAddress a = address(selector, element); Boolean yes = false;
    return AudioObjectHasProperty(object, &a) && AudioObjectIsPropertySettable(object, &a, &yes) == noErr && yes;
}
uint64_t player_ca_now(void) {
    mach_timebase_info_data_t tb; mach_timebase_info(&tb);
    return (uint64_t)(((__uint128_t)mach_absolute_time() * tb.numer) / tb.denom);
}
static uint64_t host_ns(player_ca *s, uint64_t ticks) {
    return (uint64_t)(((__uint128_t)ticks * s->timebase.numer) / s->timebase.denom);
}
static OSStatus changed(AudioObjectID object, UInt32 count, const AudioObjectPropertyAddress *properties, void *context) {
    (void)object;
    player_ca *s = registry_acquire((uintptr_t)context);
    if (!s) return noErr;
    for (UInt32 i = 0; i < count; ++i) {
        switch (properties[i].mSelector) {
            case kAudioDevicePropertyIOStoppedAbnormally:
                atomic_fetch_or_explicit(&s->flags, 4, memory_order_release); break;
            case kAudioDevicePropertyDeviceIsAlive: case kAudioDevicePropertyStreams:
            case kAudioDevicePropertyNominalSampleRate: case kAudioDevicePropertyHogMode:
            case kAudioStreamPropertyVirtualFormat: case kAudioStreamPropertyPhysicalFormat:
                atomic_fetch_or_explicit(&s->flags, 1, memory_order_release); break;
            /* As PortAudio: these only change the latency, which is read again. */
            case kAudioDevicePropertyLatency: case kAudioDevicePropertySafetyOffset:
            case kAudioDevicePropertyBufferFrameSize:
                atomic_fetch_or_explicit(&s->flags, 8, memory_order_release); break;
            default: break;
        }
    }
    registry_leave();
    return noErr;
}
static AudioObjectPropertyAddress listen_address(void) {
    AudioObjectPropertyAddress a = { kAudioObjectPropertySelectorWildcard, kAudioObjectPropertyScopeWildcard, kAudioObjectPropertyElementWildcard }; return a;
}
static int resolve(const char *uid, AudioDeviceID *device) {
    if (!uid) {
        AudioObjectPropertyAddress a = { kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain };
        UInt32 n = sizeof(*device);
        return AudioObjectGetPropertyData(kAudioObjectSystemObject, &a, 0, NULL, &n, device);
    }
    CFStringRef string = CFStringCreateWithCString(NULL, uid, kCFStringEncodingUTF8);
    if (!string) return -1;
    *device = kAudioObjectUnknown;
    UInt32 n = sizeof(*device);
    AudioObjectPropertyAddress a = { kAudioHardwarePropertyTranslateUIDToDevice, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain };
    OSStatus status = AudioObjectGetPropertyData(kAudioObjectSystemObject, &a, sizeof(string), &string, &n, device);
    CFRelease(string);
    if (status) return status;
    /* A UID that names no device gets its own status. */
    return n == sizeof(*device) && *device != kAudioObjectUnknown ? noErr : kAudioHardwareBadDeviceError;
}
/* IDs of all audio devices, at most `capacity`. */
int player_ca_devices(uint32_t *ids, size_t capacity, size_t *used) {
    AudioObjectPropertyAddress a = { kAudioHardwarePropertyDevices, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain };
    UInt32 bytes = 0;
    OSStatus status = AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &a, 0, NULL, &bytes);
    if (status || bytes % sizeof(AudioDeviceID) || bytes / sizeof(AudioDeviceID) > capacity) return -1;
    status = AudioObjectGetPropertyData(kAudioObjectSystemObject, &a, 0, NULL, &bytes, ids);
    if (status || bytes % sizeof(AudioDeviceID) || bytes / sizeof(AudioDeviceID) > capacity) return -1;
    *used = bytes / sizeof(AudioDeviceID); return 0;
}
/* UID and name of an output device; 1 when the device has no output channel. */
int player_ca_device_text(uint32_t device, char *uid, size_t uid_capacity, char *name, size_t name_capacity) {
    AudioObjectPropertyAddress a = { kAudioDevicePropertyStreamConfiguration, kAudioDevicePropertyScopeOutput, kAudioObjectPropertyElementMain };
    UInt32 bytes = 0;
    if (AudioObjectGetPropertyDataSize(device, &a, 0, NULL, &bytes) || bytes < offsetof(AudioBufferList, mBuffers) || bytes > 65536) return -1;
    AudioBufferList *list = malloc(bytes); if (!list) return -1;
    OSStatus status = AudioObjectGetPropertyData(device, &a, 0, NULL, &bytes, list);
    int output = 0;
    if (!status && bytes >= offsetof(AudioBufferList, mBuffers) && list->mNumberBuffers <= (bytes - offsetof(AudioBufferList, mBuffers)) / sizeof(AudioBuffer)) {
        for (UInt32 i = 0; i < list->mNumberBuffers; ++i) if (list->mBuffers[i].mNumberChannels) output = 1;
    }
    free(list); if (!output) return 1;
    CFStringRef text = NULL;
    a = (AudioObjectPropertyAddress){ kAudioDevicePropertyDeviceUID, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain };
    bytes = sizeof(text);
    if (AudioObjectGetPropertyData(device, &a, 0, NULL, &bytes, &text) || !text) return -1;
    Boolean ok = CFStringGetCString(text, uid, (CFIndex)uid_capacity, kCFStringEncodingUTF8); CFRelease(text);
    if (!ok) return -1;
    a.mSelector = kAudioObjectPropertyName; bytes = sizeof(text); text = NULL;
    if (AudioObjectGetPropertyData(device, &a, 0, NULL, &bytes, &text) || !text) return -1;
    ok = CFStringGetCString(text, name, (CFIndex)name_capacity, kCFStringEncodingUTF8); CFRelease(text);
    return ok ? 0 : -1;
}
static int db_control(AudioDeviceID d, UInt32 element, player_db *out) {
    AudioValueRange range;
    if (!writable(d, kAudioDevicePropertyVolumeDecibels, element) ||
        get(d, kAudioDevicePropertyVolumeRangeDecibels, element, sizeof(range), &range)) return 0;
    if (isnan(range.mMinimum) || !isfinite(range.mMaximum) || range.mMinimum > range.mMaximum) return 0;
    Float32 value;
    if (get(d, kAudioDevicePropertyVolumeDecibels, element, sizeof(value), &value) || isnan(value) || value < range.mMinimum || value > range.mMaximum) return 0;
    out->element = element; out->minimum = range.mMinimum; out->maximum = range.mMaximum;
    UInt32 mute;
    out->mute = writable(d, kAudioDevicePropertyMute, element) && !get(d, kAudioDevicePropertyMute, element, sizeof(mute), &mute);
    return 1;
}
static void volume_offer(AudioDeviceID d, player_opened *out) {
    UInt32 channels[2] = {0, 0};
    if (!get(d, kAudioDevicePropertyPreferredChannelsForStereo, 0, sizeof(channels), channels) &&
        channels[0] && channels[1] && channels[0] != channels[1] && db_control(d, channels[0], &out->volume[0]) && db_control(d, channels[1], &out->volume[1])) out->volume_kind = 2;
    else if (db_control(d, 0, &out->volume[0])) out->volume_kind = 1;
}
static player_format describe(AudioStreamBasicDescription f) {
    return (player_format){ f.mSampleRate, f.mFormatID, f.mFormatFlags, f.mBytesPerFrame, f.mChannelsPerFrame, f.mBitsPerChannel };
}
static int shared_access(AudioStreamBasicDescription format, int exclusive) {
    if (exclusive || !(format.mFormatFlags & kAudioFormatFlagIsNonMixable)) return 0;
    /* Only reads the process-wide auto-hog setting. */
    UInt32 auto_hog = 1, n = sizeof(auto_hog);
    AudioObjectPropertyAddress a = { kAudioHardwarePropertyHogModeIsAllowed, kAudioObjectPropertyScopeGlobal, 0 };
    return AudioObjectGetPropertyData(kAudioObjectSystemObject, &a, 0, NULL, &n, &auto_hog) || auto_hog ? -1 : 0;
}
static int same_format(AudioStreamBasicDescription a, AudioStreamBasicDescription b) {
    return a.mSampleRate == b.mSampleRate && a.mFormatID == b.mFormatID && a.mFormatFlags == b.mFormatFlags &&
        a.mBytesPerPacket == b.mBytesPerPacket && a.mFramesPerPacket == b.mFramesPerPacket && a.mBytesPerFrame == b.mBytesPerFrame &&
        a.mChannelsPerFrame == b.mChannelsPerFrame && a.mBitsPerChannel == b.mBitsPerChannel;
}
/* Whether the stream carries DoP at `rate` bit for bit: non-mixable two-channel
   interleaved little-endian integer, 24 bits in 32 or 32 bits. */
static int dop_carrier(AudioStreamBasicDescription physical, AudioStreamBasicDescription virtual, uint32_t rate) {
    return physical.mSampleRate == rate && virtual.mSampleRate == rate &&
        physical.mFormatID == kAudioFormatLinearPCM && virtual.mFormatID == kAudioFormatLinearPCM &&
        (physical.mFormatFlags & kAudioFormatFlagIsSignedInteger) && !(physical.mFormatFlags & kAudioFormatFlagIsFloat) &&
        physical.mChannelsPerFrame == 2 && physical.mBitsPerChannel >= 24 &&
        (virtual.mFormatFlags & kAudioFormatFlagIsNonMixable) && (virtual.mFormatFlags & kAudioFormatFlagIsSignedInteger) &&
        !(virtual.mFormatFlags & (kAudioFormatFlagIsFloat | kAudioFormatFlagIsBigEndian | kAudioFormatFlagIsNonInterleaved)) &&
        virtual.mChannelsPerFrame == 2 && virtual.mBytesPerFrame == 8 &&
        (virtual.mBitsPerChannel == 24 || virtual.mBitsPerChannel == 32);
}
/* Latency of the output in seconds: device, stream and safety offset frames
   plus the output unit's own. As in PortAudio, a property that cannot be read
   counts as zero. */
static double latency_of(player_ca *s, double rate) {
    UInt32 device_latency = 0, stream_latency = 0, safety = 0;
    (void)get(s->device, kAudioDevicePropertyLatency, 0, sizeof(device_latency), &device_latency);
    AudioObjectPropertyAddress a = { kAudioStreamPropertyLatency, kAudioObjectPropertyScopeGlobal, 0 };
    UInt32 n = sizeof(stream_latency);
    if (AudioObjectGetPropertyData(s->stream, &a, 0, NULL, &n, &stream_latency)) stream_latency = 0;
    (void)get(s->device, kAudioDevicePropertySafetyOffset, 0, sizeof(safety), &safety);
    double latency = ((double)device_latency + stream_latency + safety) / rate;
    if (s->unit) {
        Float64 unit = 0; n = sizeof(unit);
        if (!AudioUnitGetProperty(s->unit, kAudioUnitProperty_Latency, kAudioUnitScope_Global, 0, &unit, &n) &&
            isfinite(unit) && unit > 0) latency += unit;
    }
    return latency;
}
/* Reads the device without changing it: UID and name. */
int player_ca_query(const char *uid, char *actual_uid, size_t uid_capacity, char *name,
                    size_t name_capacity) {
    AudioDeviceID device = 0;
    OSStatus status = resolve(uid, &device);
    if (status) return status;
    if (!device) return kAudioHardwareBadDeviceError;
    CFStringRef text = NULL;
    if (get(device, kAudioDevicePropertyDeviceUID, 0, sizeof(text), &text) || !text) return -1;
    Boolean ok = CFStringGetCString(text, actual_uid, (CFIndex)uid_capacity, kCFStringEncodingUTF8); CFRelease(text);
    if (!ok) return -1;
    AudioObjectPropertyAddress a = { kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain };
    UInt32 bytes = sizeof(text); text = NULL;
    if (AudioObjectGetPropertyData(device, &a, 0, NULL, &bytes, &text) || !text) return -1;
    ok = CFStringGetCString(text, name, (CFIndex)name_capacity, kCFStringEncodingUTF8); CFRelease(text);
    return ok ? 0 : -1;
}
static int stream_id(AudioDeviceID device, AudioStreamID *stream) {
    AudioObjectPropertyAddress a = address(kAudioDevicePropertyStreams, 0); UInt32 bytes = 0;
    if (AudioObjectGetPropertyDataSize(device, &a, 0, NULL, &bytes) || bytes != sizeof(*stream)) return -1;
    return AudioObjectGetPropertyData(device, &a, 0, NULL, &bytes, stream);
}
/* Zeroes every buffer of data, so that a render that fails never leaves the
   unit's buffers with what they held. */
static void silence(AudioBufferList *data) {
    if (!data) return;
    for (UInt32 i = 0; i < data->mNumberBuffers; ++i)
        if (data->mBuffers[i].mData) memset(data->mBuffers[i].mData, 0, data->mBuffers[i].mDataByteSize);
}
/* Caller holds the C registry entry across this entire C -> Rust -> C call. */
static OSStatus render_claimed(player_ca *s, const AudioTimeStamp *time, UInt32 frames, AudioBufferList *data) {
    OSStatus status = noErr;
    if (!data || !frames || frames > s->maximum ||
        !((data->mNumberBuffers == 1 && data->mBuffers[0].mNumberChannels == 2 &&
           data->mBuffers[0].mData && data->mBuffers[0].mDataByteSize >= (uint64_t)frames * 8) ||
          (data->mNumberBuffers == 2 && data->mBuffers[0].mNumberChannels == 1 && data->mBuffers[1].mNumberChannels == 1 &&
           data->mBuffers[0].mData && data->mBuffers[1].mData && data->mBuffers[0].mDataByteSize >= (uint64_t)frames * 4 && data->mBuffers[1].mDataByteSize >= (uint64_t)frames * 4))) {
        silence(data);
        status = -1;
    } else {
        for (UInt32 i = 0; i < data->mNumberBuffers; ++i) memset(data->mBuffers[i].mData, 0, (size_t)frames * 4 * data->mBuffers[i].mNumberChannels);
        void *a = data->mNumberBuffers ? data->mBuffers[0].mData : NULL;
        size_t an = data->mNumberBuffers ? data->mBuffers[0].mDataByteSize : 0;
        void *b = data->mNumberBuffers == 2 ? data->mBuffers[1].mData : NULL;
        size_t bn = data->mNumberBuffers == 2 ? data->mBuffers[1].mDataByteSize : 0;
        uint64_t host = time && (time->mFlags & kAudioTimeStampHostTimeValid) ? host_ns(s, time->mHostTime) : 0;
        uint32_t channels = data->mNumberBuffers ? data->mBuffers[0].mNumberChannels : 0;
        if (s->render(s->context, a, an, b, bn, channels, frames, host_ns(s, mach_absolute_time()), host)) {
            silence(data);
            status = -1;
        }
    }
    if (status) atomic_fetch_or_explicit(&s->flags, 2, memory_order_release);
    return status;
}
static OSStatus render_unit(void *ref, AudioUnitRenderActionFlags *flags, const AudioTimeStamp *time,
                            UInt32 bus, UInt32 frames, AudioBufferList *data) {
    (void)flags; (void)bus;
    player_ca *s = registry_acquire((uintptr_t)ref);
    /* A closed or stale registration ends the render with an error and
       silence: the unit's buffers are not zeroed on entry. */
    if (!s) {
        silence(data);
        return kAudio_ParamError;
    }
    OSStatus status = render_claimed(s, time, frames, data);
    registry_leave();
    return status;
}
static OSStatus render_device(AudioObjectID device, const AudioTimeStamp *now, const AudioBufferList *input,
                             const AudioTimeStamp *input_time, AudioBufferList *output, const AudioTimeStamp *time, void *ref) {
    (void)device; (void)now; (void)input; (void)input_time;
    player_ca *s = registry_acquire((uintptr_t)ref);
    /* IOProc buffers arrive zeroed and the return status is ignored
       (AudioHardware.h): a closed or stale registration leaves them untouched.
       A failed admission is latched by registry_acquire. */
    if (!s) return noErr;
    UInt32 frames = 0;
    if (output && output->mNumberBuffers && s->format.mBytesPerFrame)
        frames = output->mBuffers[0].mDataByteSize / s->format.mBytesPerFrame;
    (void)render_claimed(s, time, frames, output);
    registry_leave();
    return noErr;
}
/* Whether status says that the object of a call is gone, as when the DAC is unplugged. */
static int gone(OSStatus status) {
    return status == kAudioHardwareBadDeviceError || status == kAudioHardwareBadObjectError;
}
/* The status of a step that undoes something on the device: done when the device is gone,
   which takes what the step undoes with it. */
static OSStatus undone(OSStatus status) { return gone(status) ? noErr : status; }
/* Stops and tears down the stream; on any failure s is kept so that close can
   be retried, and the caller keeps the Rust context alive too. */
int player_ca_close(player_ca *s) {
    if (registry_close(s)) return -1;
    OSStatus status;
    if (s->started) {
        status = undone(s->unit ? AudioOutputUnitStop(s->unit) : AudioDeviceStop(s->device, s->proc));
        if (status) return status;
        s->started = 0;
    }
    if (s->unit) {
        if (s->callback_installed) {
            AURenderCallbackStruct callback = { NULL, NULL };
            status = AudioUnitSetProperty(s->unit, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input, 0, &callback, sizeof(callback));
            if (status) return status;
            s->callback_installed = 0;
        }
        if (!registry_drained(s)) return -1;
        if (s->initialized) { if ((status = undone(AudioUnitUninitialize(s->unit)))) return status; s->initialized = 0; }
        if ((status = AudioComponentInstanceDispose(s->unit))) return status;
        s->unit = NULL;
    }
    if (s->proc) { if ((status = undone(AudioDeviceDestroyIOProcID(s->device, s->proc)))) return status; s->proc = NULL; }
    if (s->listener) {
        AudioObjectPropertyAddress a = listen_address();
        if ((status = undone(AudioObjectRemovePropertyListener(s->device, &a, changed, (void *)s->generation)))) return status;
        s->listener = 0;
    }
    if (s->stream_listener) {
        AudioObjectPropertyAddress a = listen_address();
        if ((status = undone(AudioObjectRemovePropertyListener(s->stream, &a, changed, (void *)s->generation)))) return status;
        s->stream_listener = 0;
    }
    if (!registry_drained(s)) return -1;
    /* Restore what exclusive open changed: physical format, rate and hog mode. */
    if (s->changed_format) { if ((status = undone(set(s->stream, kAudioStreamPropertyPhysicalFormat, 0, sizeof(s->old_physical), &s->old_physical)))) return status; s->changed_format = 0; }
    if (s->changed_rate) { if ((status = undone(set(s->device, kAudioDevicePropertyNominalSampleRate, 0, sizeof(s->old_rate), &s->old_rate)))) return status; s->changed_rate = 0; }
    if (s->hog) {
        pid_t owner = -1;
        if (undone(get(s->device, kAudioDevicePropertyHogMode, 0, sizeof(owner), &owner))) return -1;
        if (owner == getpid() &&
            undone(set(s->device, kAudioDevicePropertyHogMode, 0, sizeof(owner), &owner))) return -1;
        s->hog = 0;
    }
    s->cleaned = 1; return 0;
}
/* Frees s and vacates the registration. Called after a successful close, once
   the Rust gate is closed with no entry. */
int player_ca_release(player_ca *s) {
    if (!s->cleaned || !registry_drained(s)) return -1;
    uint64_t vacant = registry_closed_state(s) & ~REG_RESERVED;
    registry_pointer = NULL;
    free(s);
    atomic_store_explicit(&registry_gate, vacant, memory_order_release);
    return 0;
}
/* Opens the device for `rate`: an IOProc for DoP, the HAL output unit for PCM.
   out_handle is set even on partial failure, so that close cleans up. */
int player_ca_open(const char *uid, uint32_t rate, uint32_t exclusive, uint32_t dop,
                   uint32_t maximum, player_render render, void *context,
                   player_ca **out_handle, player_opened *out) {
    *out_handle = NULL;
    player_ca *s = calloc(1, sizeof(*s)); if (!s) return -1;
    int reservation = registry_reserve(s);
    if (reservation) { free(s); return reservation; }
    *out_handle = s;
    s->render = render; s->context = context; s->maximum = maximum;
    s->exclusive = exclusive != 0;
    if (mach_timebase_info(&s->timebase) != KERN_SUCCESS || !s->timebase.denom) return -1;
    OSStatus resolved = resolve(uid, &s->device);
    if (resolved) return resolved;
    if (!s->device) return kAudioHardwareBadDeviceError;
    if (stream_id(s->device, &s->stream)) return -1;
    UInt32 alive = 0;
    if (get(s->device, kAudioDevicePropertyDeviceIsAlive, 0, sizeof(alive), &alive) || !alive) return -1;
    if (!exclusive) {
        pid_t owner = -1;
        if (!get(s->device, kAudioDevicePropertyHogMode, 0, sizeof(owner), &owner) && owner != -1) return -1;
    }
    if (exclusive) {
        pid_t owner = -1;
        if (get(s->device, kAudioDevicePropertyHogMode, 0, sizeof(owner), &owner) || owner != -1) return -1;
        if (set(s->device, kAudioDevicePropertyHogMode, 0, sizeof(owner), &owner)) return -1;
        s->hog = 1;
        if (get(s->device, kAudioDevicePropertyHogMode, 0, sizeof(owner), &owner) || owner != getpid()) return -1;
        if (get(s->device, kAudioDevicePropertyNominalSampleRate, 0, sizeof(s->old_rate), &s->old_rate)) return -1;
        if (s->old_rate != rate) { double requested = rate; s->changed_rate = 1;
            if (set(s->device, kAudioDevicePropertyNominalSampleRate, 0, sizeof(requested), &requested)) return -1;
            /* The HAL applies the new nominal rate asynchronously (~100 ms). */
            double actual = 0;
            for (int wait = 0; wait < 200; wait++) {
                if (get(s->device, kAudioDevicePropertyNominalSampleRate, 0, sizeof(actual), &actual)) return -1;
                if (actual == rate) break;
                usleep(10000);
            }
            if (actual != rate) return -1;
        }
    }
    /* The stream plays at the device's nominal rate only, which exclusive
       access has just set: shared access leaves the rate to whoever set it and
       never lets the HAL resample. */
    double nominal = 0;
    if (get(s->device, kAudioDevicePropertyNominalSampleRate, 0, sizeof(nominal), &nominal)) return -1;
    if (nominal != rate) { out->physical_rate = nominal; return PLAYER_CA_OTHER_RATE; }
    AudioStreamBasicDescription physical, virtual;
    if (get(s->stream, kAudioStreamPropertyPhysicalFormat, 0, sizeof(physical), &physical) ||
        get(s->stream, kAudioStreamPropertyVirtualFormat, 0, sizeof(virtual), &virtual)) return -1;
    if (shared_access(virtual, exclusive)) return -1;
    if (dop) {
        /* Exclusive access switches the stream to a non-mixable integer physical
           format the device offers at `rate`, 24 bits in 32 first, then 32 bits;
           close restores the previous one. Shared access never changes the
           device: it qualifies only when the stream already carries DoP and the
           process has disabled auto-hog, since nonmixable IO hogs the device by
           default (AudioHardware.h). That setting is only read here. */
        if (exclusive && !dop_carrier(physical, virtual, rate)) {
            AudioObjectPropertyAddress a = { kAudioStreamPropertyAvailablePhysicalFormats, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain };
            UInt32 bytes = 0;
            if (AudioObjectGetPropertyDataSize(s->stream, &a, 0, NULL, &bytes) || bytes % sizeof(AudioStreamRangedDescription) || bytes > 65536) return -1;
            AudioStreamRangedDescription *ranges = malloc(bytes ? bytes : 1);
            if (!ranges) return -1;
            OSStatus status = AudioObjectGetPropertyData(s->stream, &a, 0, NULL, &bytes, ranges);
            AudioStreamBasicDescription chosen = { 0 };
            if (!status) for (size_t i = 0; i < bytes / sizeof(*ranges); ++i) {
                AudioStreamBasicDescription f = ranges[i].mFormat;
                f.mSampleRate = rate;
                if (rate < ranges[i].mSampleRateRange.mMinimum || rate > ranges[i].mSampleRateRange.mMaximum ||
                    !(f.mFormatFlags & kAudioFormatFlagIsNonMixable) || !dop_carrier(f, f, rate)) continue;
                if (!chosen.mFormatID || (f.mBitsPerChannel == 24 && chosen.mBitsPerChannel != 24)) chosen = f;
            }
            free(ranges);
            if (status || !chosen.mFormatID) return -1;
            s->old_physical = physical; s->changed_format = 1;
            if (set(s->stream, kAudioStreamPropertyPhysicalFormat, 0, sizeof(chosen), &chosen)) return -1;
            /* The HAL applies the new physical format asynchronously, as the rate. */
            for (int wait = 0; wait < 200; wait++) {
                if (get(s->stream, kAudioStreamPropertyPhysicalFormat, 0, sizeof(physical), &physical) ||
                    get(s->stream, kAudioStreamPropertyVirtualFormat, 0, sizeof(virtual), &virtual)) return -1;
                if (same_format(physical, chosen)) break;
                usleep(10000);
            }
        }
        if (!dop_carrier(physical, virtual, rate)) return -1;
        s->format = virtual;
        out->representation = virtual.mBitsPerChannel == 32 || (virtual.mFormatFlags & kAudioFormatFlagIsAlignedHigh) ? 1 : 2;
        UInt32 n = 0;
        if (get(s->device, kAudioDevicePropertyBufferFrameSize, 0, sizeof(n), &n) || !n || n > maximum) return -1;
        UInt32 variable = n;
        (void)get(s->device, kAudioDevicePropertyUsesVariableBufferFrameSizes, 0, sizeof(variable), &variable);
        if (!variable) variable = n;
        if (variable < n || variable > maximum) return -1;
        maximum = variable;
        if (AudioDeviceCreateIOProcID(s->device, render_device, (void *)s->generation, &s->proc)) return -1;
    } else {
        AudioComponentDescription description = { kAudioUnitType_Output, kAudioUnitSubType_HALOutput, kAudioUnitManufacturer_Apple, 0, 0 };
        AudioComponent component = AudioComponentFindNext(NULL, &description);
        if (!component || AudioComponentInstanceNew(component, &s->unit)) return -1;
        UInt32 enable = 1, disable = 0;
        if (AudioUnitSetProperty(s->unit, kAudioOutputUnitProperty_EnableIO, kAudioUnitScope_Output, 0, &enable, sizeof(enable)) ||
            AudioUnitSetProperty(s->unit, kAudioOutputUnitProperty_EnableIO, kAudioUnitScope_Input, 1, &disable, sizeof(disable)) ||
            AudioUnitSetProperty(s->unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0, &s->device, sizeof(s->device))) return -1;
        s->format = (AudioStreamBasicDescription){ rate, kAudioFormatLinearPCM, kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked, 8, 1, 8, 2, 32, 0 };
        AURenderCallbackStruct callback = { render_unit, (void *)s->generation };
        if (AudioUnitSetProperty(s->unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 0, &s->format, sizeof(s->format)) ||
            AudioUnitSetProperty(s->unit, kAudioUnitProperty_MaximumFramesPerSlice, kAudioUnitScope_Global, 0, &maximum, sizeof(maximum))) return -1;
        s->callback_installed = 1;
        if (AudioUnitSetProperty(s->unit, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input, 0, &callback, sizeof(callback)) || AudioUnitInitialize(s->unit)) return -1;
        s->initialized = 1;
        AudioStreamBasicDescription actual; UInt32 n = sizeof(actual);
        if (AudioUnitGetProperty(s->unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 0, &actual, &n) ||
            actual.mSampleRate != rate || actual.mChannelsPerFrame != 2 || actual.mBitsPerChannel != 32 ||
            actual.mBytesPerFrame != 8 || actual.mFormatID != kAudioFormatLinearPCM ||
            !(actual.mFormatFlags & kAudioFormatFlagIsSignedInteger) ||
            (actual.mFormatFlags & (kAudioFormatFlagIsFloat | kAudioFormatFlagIsBigEndian | kAudioFormatFlagIsNonInterleaved))) return -1;
        /* The callback buffers hold s->maximum frames: a unit that asks for
           larger slices is refused. */
        n = sizeof(maximum);
        if (AudioUnitGetProperty(s->unit, kAudioUnitProperty_MaximumFramesPerSlice, kAudioUnitScope_Global, 0, &maximum, &n) || maximum > s->maximum) return -1;
        out->representation = 0;
    }
    AudioObjectPropertyAddress a = listen_address();
    if (AudioObjectAddPropertyListener(s->device, &a, changed, (void *)s->generation)) return -1;
    s->listener = 1;
    if (AudioObjectAddPropertyListener(s->stream, &a, changed, (void *)s->generation)) return -1;
    s->stream_listener = 1;
    /* Initialization may have changed the device formats: read them now. */
    if (get(s->stream, kAudioStreamPropertyPhysicalFormat, 0, sizeof(physical), &physical) ||
        get(s->stream, kAudioStreamPropertyVirtualFormat, 0, sizeof(virtual), &virtual)) return -1;
    if (!isfinite(physical.mSampleRate) || physical.mSampleRate <= 0 || !isfinite(virtual.mSampleRate) || virtual.mSampleRate <= 0) return -1;
    if (shared_access(virtual, exclusive)) return -1;
    s->qualified_virtual = virtual; s->qualified_physical = physical;
    out->device = s->device; out->maximum_frames = maximum;
    out->virtual_rate = virtual.mSampleRate; out->physical_rate = physical.mSampleRate;
    out->virtual_format = describe(virtual); out->physical_format = describe(physical);
    out->latency = latency_of(s, physical.mSampleRate);
    volume_offer(s->device, out); return registry_activate(s);
}
int player_ca_start(player_ca *s) {
    if (registry_faulted(s)) return -1;
    AudioStreamBasicDescription physical, virtual;
    if (get(s->stream, kAudioStreamPropertyPhysicalFormat, 0, sizeof(physical), &physical) ||
        get(s->stream, kAudioStreamPropertyVirtualFormat, 0, sizeof(virtual), &virtual) ||
        !same_format(physical, s->qualified_physical) || !same_format(virtual, s->qualified_virtual) || shared_access(virtual, s->exclusive)) return -1;
    s->started = 1; /* even a failed start may have run callbacks */
    OSStatus status = s->unit ? AudioOutputUnitStart(s->unit) : AudioDeviceStart(s->device, s->proc);
    if (!status && !s->exclusive) {
        pid_t owner = -1;
        OSStatus hog_status = get(s->device, kAudioDevicePropertyHogMode, 0, sizeof(owner), &owner);
        if (hog_status && (virtual.mFormatFlags & kAudioFormatFlagIsNonMixable)) return -1;
        if (owner == getpid()) { s->hog = 1; return -1; } /* shared start hogged the device: fail */
    }
    return status;
}
int player_ca_poll(player_ca *s) {
    /* Checked first, since a fault may come with no notification. The fault
       generation is never reset: an old one neither hides nor fakes a fault of
       this stream. */
    if (registry_faulted(s)) return -1;
    uint32_t flags = atomic_exchange_explicit(&s->flags, 0, memory_order_acq_rel);
    if (flags) {
        /* Device gone (unplugged): a distinct status, so the owner closes and reopens it. */
        UInt32 alive = 0;
        OSStatus status = get(s->device, kAudioDevicePropertyDeviceIsAlive, 0, sizeof(alive), &alive);
        if (gone(status) || (!status && !alive)) return kAudioHardwareBadDeviceError;
        if (status) return -1;
    }
    if (flags & (2 | 4)) return -1;
    /* A change of rate, format, streams or hog invalidates the stream: the
       owner closes and reopens it. */
    if (flags & 1) return PLAYER_CA_RECONFIGURED;
    return flags & 8 ? PLAYER_CA_LATENCY : 0;
}
/* Latency of the open stream in seconds, read again after it changed. */
double player_ca_latency(player_ca *s) {
    return latency_of(s, s->qualified_physical.mSampleRate);
}
int player_ca_volume(uint32_t device, uint32_t element, double db, int read_mute,
                     double *actual, uint32_t *actual_mute, int32_t *write_status) {
    Float32 value = (Float32)db;
    /* A level the device rejects is reported through write_status; the level is read back anyway. */
    *write_status = (int32_t)set(device, kAudioDevicePropertyVolumeDecibels, element, sizeof(value), &value);
    if (get(device, kAudioDevicePropertyVolumeDecibels, element, sizeof(value), &value)) return -1;
    *actual = value;
    *actual_mute = 0;
    /* The mute is the user's: it is read, never set. */
    if (read_mute && get(device, kAudioDevicePropertyMute, element, sizeof(*actual_mute), actual_mute)) *actual_mute = 0;
    return 0;
}
