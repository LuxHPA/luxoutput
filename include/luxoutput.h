/* luxoutput: the native audio output of Lux.
 *
 * The library lists the output devices and their volume controls, reads what a device
 * takes, and opens it exactly as asked or refuses. An open output owns its audio thread:
 * the ALSA, OSS and WASAPI write loops and the CoreAudio and ASIO callbacks take the
 * frames the application writes into a single-producer, single-consumer ring, and write
 * silence in the opened representation when the ring is empty. Timing, packing and
 * software volume stay with the application; the library adapts the frames to the device
 * and reports the position.
 *
 * Every function may be called from any thread, except that one output takes one call at a
 * time. Strings are UTF-8 and NUL-terminated. A function that fails returns a negative
 * LUX_ERR_* code and records the reason for lux_last_error on the calling thread.
 *
 * SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
 * SPDX-License-Identifier: GPL-3.0-or-later
 */
#ifndef LUXOUTPUT_H
#define LUXOUTPUT_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Version of this interface; lux_abi_version returns the version the library implements. */
#define LUX_ABI_VERSION 12u

/* Results. */
#define LUX_OK 0                 /* the call succeeded */
#define LUX_ERR_INVALID (-1)     /* an argument or state the call cannot take */
#define LUX_ERR_BUSY (-2)        /* another process or stream holds the device */
#define LUX_ERR_REFUSED (-3)     /* the device does not open the request exactly */
#define LUX_ERR_LOST (-4)        /* the device is gone or its stream failed: close and reopen */
#define LUX_ERR_UNSUPPORTED (-5) /* the backend is not in this build */
#define LUX_ERR_NATIVE (-6)      /* a system call failed; lux_last_error tells which */
#define LUX_ERR_TIMEOUT (-7)     /* lux_flush did not complete in time */
#define LUX_ERR_VOLUME (-8)      /* hardware volume asked of a device without a usable control */
#define LUX_ERR_COMPLETION (-9)  /* when the frames drained play is unknown: the output is
                                  * lost, close and reopen */

/* Backends; lux_backends returns the set of this build as bits (1 << backend). */
#define LUX_BACKEND_ALSA 1u      /* ALSA, Linux */
#define LUX_BACKEND_COREAUDIO 2u /* CoreAudio, macOS */
#define LUX_BACKEND_OSS 3u       /* OSS through sound(4), FreeBSD */
#define LUX_BACKEND_WASAPI 4u    /* WASAPI, Windows */
#define LUX_BACKEND_ASIO 5u      /* ASIO, Windows, in builds with the asio feature */
/* Android drivers, the most direct first; lux_backends has those that play on some output. */
#define LUX_BACKEND_ANDROID_USB 6u              /* USB DAC driven by the library (UAC) */
#define LUX_BACKEND_ANDROID_BUILT_IN_DAC 7u     /* built-in DAC on the native AudioTrack */
#define LUX_BACKEND_ANDROID_BIT_PERFECT 8u      /* AudioTrack with the bit-perfect mixer */
#define LUX_BACKEND_ANDROID_DIRECT_OFFLOAD 9u   /* direct AudioTrack, offload */
#define LUX_BACKEND_ANDROID_DIRECT_HW_AV_SYNC 10u /* direct AudioTrack, HW A/V sync */
#define LUX_BACKEND_ANDROID_DIRECT_OPENSL 11u   /* OpenSL ES on a direct output */
#define LUX_BACKEND_ANDROID_AAUDIO_EXCLUSIVE 12u /* AAudio in exclusive (MMAP) mode */
#define LUX_BACKEND_ANDROID_AAUDIO_SHARED 13u   /* AAudio in shared mode */
#define LUX_BACKEND_ANDROID_AUDIO_TRACK 14u     /* AudioTrack through the mixer */
#define LUX_BACKEND_ANDROID_OPENSL 15u          /* OpenSL ES through the mixer */

/* PCM storage of one sample of one channel. */
#define LUX_PCM_S16_LE 1u   /* 16 bits, little-endian */
#define LUX_PCM_S16_BE 2u   /* 16 bits, big-endian */
#define LUX_PCM_S24_3LE 3u  /* 24 bits in three bytes */
#define LUX_PCM_S24_3BE 4u  /* 24 bits in three bytes, big-endian */
#define LUX_PCM_S24_LE 5u   /* 24 bits right-aligned and sign-extended in four bytes */
#define LUX_PCM_S32_LE 6u   /* 32 bits, little-endian */
#define LUX_PCM_S32_BE 7u   /* 32 bits, big-endian */
#define LUX_PCM_FLOAT_LE 8u /* 32-bit float carrying 24 bits */

/* DSD storage of one channel: native DSD in a word, or DoP in a PCM carrier. */
#define LUX_DSD_U8 1u           /* 8 bits, first bit most significant */
#define LUX_DSD_U8_LSB 2u       /* 8 bits, first bit least significant */
#define LUX_DSD_U16_LE 3u       /* 16-bit LE word, earliest byte most significant */
#define LUX_DSD_U16_BE 4u       /* 16-bit BE word, earliest byte first */
#define LUX_DSD_U32_LE 5u       /* 32-bit LE word, earliest byte most significant */
#define LUX_DSD_U32_BE 6u       /* 32-bit BE word, earliest byte first */
#define LUX_DSD_U32_BE_LSB 7u   /* 32 bits, bytes in order, first bit of each least significant */
#define LUX_DSD_U8_IN16_LE 8u   /* 8 bits in the high byte of a zero-padded 16-bit LE container */
#define LUX_DSD_U8_IN24_LE 9u   /* 8 bits in the high byte of a zero-padded 24-bit LE container */
#define LUX_DSD_U8_IN32_LE 10u  /* 8 bits in the high byte of a zero-padded 32-bit LE container */
#define LUX_DSD_U16_IN24_LE 11u /* 16 bits in the high two bytes of a zero-padded 24-bit LE container */
#define LUX_DSD_U16_IN32_LE 12u /* 16 bits in the high two bytes of a zero-padded 32-bit LE container */
#define LUX_DSD_DOP_S24_3LE 13u /* DoP, packed 24-bit LE */
#define LUX_DSD_DOP_S32_LE 14u  /* DoP, 24 bits left-aligned in 32-bit LE */
#define LUX_DSD_DOP_S24_LE 15u  /* DoP, 24 bits right-aligned in 32-bit LE */
#define LUX_DSD_DOP_S24_3BE 16u /* DoP, packed 24-bit BE */
#define LUX_DSD_DOP_S32_BE 17u  /* DoP, 24 bits left-aligned in 32-bit BE */

/* Native DSD words a device query reports. */
#define LUX_WORD_U8 1u     /* 8 bits */
#define LUX_WORD_U16_LE 2u /* 16-bit little-endian */
#define LUX_WORD_U16_BE 3u /* 16-bit big-endian */
#define LUX_WORD_U32_LE 4u /* 32-bit little-endian */
#define LUX_WORD_U32_BE 5u /* 32-bit big-endian */

/* Access. In a support, LUX_ACCESS_ANY means the support holds for both. */
#define LUX_ACCESS_ANY 0u       /* in a support: both accesses */
#define LUX_ACCESS_SHARED 1u    /* through the system mixer */
#define LUX_ACCESS_EXCLUSIVE 2u /* held by the player alone */

/* Volume modes. */
#define LUX_VOLUME_SOFTWARE 0u /* the player, on the samples */
#define LUX_VOLUME_HARDWARE 1u /* the control of the device, which lux_set_volume drives */
#define LUX_VOLUME_FIXED 2u    /* nobody */

/* ALSA transfer methods. */
#define LUX_ALSA_IO_AUTO 0u /* memory-mapped, then read/write */
#define LUX_ALSA_IO_RW 1u   /* read/write */
#define LUX_ALSA_IO_MMAP 2u /* memory-mapped */
/* ALSA open workarounds (lux_config.alsa_flags). */
#define LUX_ALSA_DOUBLE_OPEN 1u /* open the device twice before playing */
#define LUX_ALSA_PCM_BRIDGE 2u  /* open PCM at 44.1 kHz on a native DSD transition */

/* Log levels, from the least verbose. */
#define LUX_LOG_ERROR 0u /* errors */
#define LUX_LOG_WARN 1u  /* warnings */
#define LUX_LOG_INFO 2u  /* information */
#define LUX_LOG_DEBUG 3u /* debugging; higher levels count as this one */

/* The device to open or query and the backend parameters. A zero field takes the default
 * of the backend. */
typedef struct lux_config {
    const char *device;          /* full ID as lux_devices lists it; NULL or "" for the default */
    const char *mixer;           /* ALSA control of -V; with ASIO, the WASAPI endpoint of the DAC */
    uint64_t alsa_buffer_frames; /* ALSA buffer in frames, or 0 */
    uint64_t alsa_period_frames; /* ALSA period in frames, or 0 */
    uint32_t backend;            /* LUX_BACKEND_* */
    uint32_t access;             /* LUX_ACCESS_SHARED or LUX_ACCESS_EXCLUSIVE */
    uint32_t volume;             /* LUX_VOLUME_* */
    uint32_t pcm_format;         /* LUX_PCM_* the PCM opens in; 0 tries the backend's order */
    uint32_t dsd_format;         /* LUX_DSD_* of -D; 0 when the output carries no DSD */
    uint32_t priority;           /* real-time priority of the ALSA output thread; 0 is 45 */
    uint32_t alsa_buffer_ms;     /* ALSA buffer in ms; with alsa_buffer_frames 0, 0 is 40 ms */
    uint32_t alsa_period_count;  /* ALSA periods per buffer; with alsa_period_frames 0, 0 is 4 */
    uint32_t alsa_io;            /* LUX_ALSA_IO_* */
    uint32_t alsa_flags;         /* LUX_ALSA_* workarounds */
    uint32_t mixer_index;        /* index of the ALSA control */
    uint32_t oss_buffer_ms;      /* OSS buffer in ms as four fragments; 0 is 40 ms */
    uint32_t latency_ms;         /* WASAPI latency over one device period, or ASIO latency; 0 default */
    uint32_t android_test_file;  /* 1: a USB DAC of Android plays a test file; its hardware volume
                                  * starts from the lowest step and the close of its driver
                                  * puts its playback path back as found */
} lux_config;

/* What lux_open asks for. */
#define LUX_KIND_PCM 1u /* PCM, in a LUX_PCM_* format */
#define LUX_KIND_DSD 2u /* DSD, in a LUX_DSD_* format: native DSD or DoP */
typedef struct lux_request {
    uint64_t ring_frames; /* ring capacity in frames; 0 makes it as deep as the device buffer */
    uint32_t rate;        /* frames per second: the PCM rate, the DoP carrier or native DSD frame rate */
    uint32_t kind;        /* LUX_KIND_* */
    uint32_t format;      /* LUX_PCM_* (0 tries the backend's order) or LUX_DSD_* */
    uint32_t reserved;    /* 0 */
} lux_request;

/* What lux_open applied. The latency is the one the device reports beyond its buffer at the
 * open; lux_status reports it as it changes. CoreAudio counts it in seconds, ASIO in frames
 * of the ring; with ALSA, OSS and WASAPI the three latency fields are 0. */
typedef struct lux_opened {
    uint64_t id;              /* the identity of the output in its events */
    uint64_t buffer_frames;   /* frames the device queues; ASIO: four driver buffers */
    uint64_t period_frames;   /* frames of one device period; ASIO: one driver buffer */
    double latency_seconds;   /* CoreAudio: output latency in seconds, valid when latency_known */
    uint32_t kind;            /* LUX_KIND_* */
    uint32_t format;          /* LUX_PCM_* or LUX_DSD_* the ring holds */
    uint32_t frame_bytes;     /* bytes of one stereo frame in the ring */
    uint32_t access;          /* LUX_ACCESS_SHARED or LUX_ACCESS_EXCLUSIVE */
    uint32_t direct;          /* 1 when the opened device is the hardware itself, with no plugin or
                                 * system mixer in between; 0 when that is not known */
    uint32_t physical_rate;   /* rate of the hardware, 0 when unknown */
    uint32_t hardware_volume; /* 1 when lux_set_volume drives a control of the device */
    uint32_t latency_frames;  /* ASIO: output latency the driver reports, in frames of the ring */
    uint32_t latency_known;   /* CoreAudio: 1 when the device reports a valid latency */
    uint32_t reserved;        /* 0 */
} lux_opened;

/* The ring of an open output. Frame n of the stream lives at
 * data + (n % capacity) * frame_bytes. *write counts the frames the application wrote and
 * *read the frames the audio thread took, both since the open; they only grow. The
 * application writes frames [*write, *read + capacity) and then stores the new *write with
 * release semantics; the audio thread loads *write with acquire semantics and stores *read
 * with release semantics. Both indices are 8-byte aligned. */
typedef struct lux_ring_info {
    uint8_t *data;         /* first byte of the ring, valid until lux_close */
    uint64_t capacity;     /* frames the ring holds when full */
    uint64_t *write;       /* frames the application wrote; the application stores it */
    const uint64_t *read;  /* frames the audio thread took; the application loads it */
    uint32_t frame_bytes;  /* bytes of one stereo frame */
    uint32_t reserved;     /* 0 */
} lux_ring_info;

/* The position of an open output. Counts are device frames since the open or the last
 * lux_flush, the silence the library wrote included, except the one that primes the buffers
 * of an ASIO driver. The latency is the one the device reports now, as in lux_opened: a
 * CoreAudio latency, once known, changes only to another valid one. */
typedef struct lux_state {
    uint64_t presented;      /* frames presented, valid when known is 1 */
    uint64_t delay;          /* frames between the frame the audio thread takes and its presentation */
    uint64_t time_ns;        /* when presented was taken, on lux_now_ns */
    uint64_t silence;        /* frames of silence the library wrote because the ring was empty */
    uint64_t silence_presented; /* frames of that silence among the presented ones */
    uint64_t underruns;      /* times the ring ran empty while the output was playing, and on
                              * Android the device ran dry */
    double latency_seconds;  /* CoreAudio: output latency in seconds, valid when latency_known */
    int32_t lost;            /* LUX_OK, or the LUX_ERR_* code that lost the output: LUX_ERR_LOST
                              * when a reopen can recover it */
    uint32_t known;          /* presented is known */
    uint32_t measured;       /* presented comes from the device clock, not from what was queued */
    uint32_t latency_frames; /* ASIO: output latency the driver reports, in frames of the ring */
    uint32_t latency_known;  /* CoreAudio: 1 when the device reports a valid latency */
    uint32_t reserved;       /* 0 */
} lux_state;

/* The level a hardware volume control holds. */
#define LUX_LEVEL_NONE 0u  /* the control did not read back */
#define LUX_LEVEL_DB 1u    /* hundredths of a dB per channel */
#define LUX_LEVEL_STEPS 2u /* raw steps within [minimum, maximum] */
#define LUX_LEVEL_MINUS_INFINITY INT32_MIN /* a LUX_LEVEL_DB channel at minus infinity */
typedef struct lux_level {
    uint32_t kind;   /* LUX_LEVEL_* */
    int32_t left;    /* left channel, in the unit of kind */
    int32_t right;   /* right channel, in the unit of kind */
    int32_t minimum; /* LUX_LEVEL_STEPS: lowest step of the control; 0 otherwise */
    int32_t maximum; /* LUX_LEVEL_STEPS: highest step of the control; 0 otherwise */
    uint32_t muted;  /* 1 when the mute of the control is on */
    uint32_t refused; /* lux_set_volume: 1 when the device rejected the write and the control
                       * stays at a level of its own; 0 otherwise */
} lux_level;

/* A level a control holds, with the gains the player adopts for it (16.16, never above it) and
   the range of the control, the device scale a player maps its neutral volume onto. */
typedef struct lux_volume {
    lux_level level;    /* the level the control holds */
    int32_t left_gain;  /* left gain the player adopts, in 16.16 */
    int32_t right_gain; /* right gain the player adopts, in 16.16 */
    int32_t minimum_centi_db; /* neutral 0, in hundredths of a dB: at least -9600 */
    int32_t maximum_centi_db; /* neutral 100, in hundredths of a dB: at most 0 */
    uint32_t reserved;        /* 0 */
} lux_volume;

/* One support of a device query. */
#define LUX_SUPPORT_PCM 1u        /* format is LUX_PCM_*, rates in Hz */
#define LUX_SUPPORT_NATIVE_DSD 2u /* format is LUX_WORD_*, rates are DSD bit rates per channel */
#define LUX_SUPPORT_DOP 3u        /* format is the LUX_PCM_* carrier, rates are DSD bit rates */
typedef struct lux_support {
    const uint32_t *rates; /* ascending */
    uint32_t rate_count;   /* entries of rates */
    uint32_t kind;         /* LUX_SUPPORT_* */
    uint32_t format;       /* LUX_PCM_* or LUX_WORD_*, as kind says */
    uint32_t access;       /* LUX_ACCESS_* */
    uint32_t range_min_hz; /* the range a PCM support declares, 0 when none */
    uint32_t range_max_hz; /* top of that range, 0 when none */
} lux_support;

/* Events, delivered on the service thread of the library, never on an audio thread. The
 * pointers are valid during the call only. */
#define LUX_EVENT_LOST 1u   /* output lost: status says why, message tells the user */
#define LUX_EVENT_VOLUME 2u /* a control took a level outside the player */
#define LUX_EVENT_LOG 3u    /* a log line of the library */
typedef struct lux_event {
    const lux_volume *volume; /* LUX_EVENT_VOLUME */
    const char *function;     /* LUX_EVENT_LOG: the function that logged */
    const char *message;      /* LUX_EVENT_LOST and LUX_EVENT_LOG */
    uint64_t output;          /* LUX_EVENT_LOST: lux_opened.id of the output */
    int64_t time_ns;          /* LUX_EVENT_LOG: wall clock, ns since 1970 */
    uint32_t kind;            /* LUX_EVENT_* */
    int32_t status;           /* LUX_EVENT_LOST */
    uint32_t level;           /* LUX_EVENT_LOG: LUX_LOG_* */
    uint32_t line;            /* LUX_EVENT_LOG */
} lux_event;

/* An open output, from lux_open until lux_close. */
typedef struct lux_output lux_output;
/* Receives one event on the service thread of the library. */
typedef void (*lux_event_fn)(void *context, const lux_event *event);
/* Receives one device: its LUX_BACKEND_*, the full ID lux_config.device takes, its name, and
 * a description or NULL. */
typedef void (*lux_device_fn)(void *context, uint32_t backend, const char *id, const char *name,
                              const char *description);
/* Receives one volume control: its name, its ID or NULL (an ALSA control has none), and its
 * index (0 for a WASAPI endpoint). */
typedef void (*lux_mixer_fn)(void *context, const char *name, const char *id, uint32_t index);
/* hardware_volume is 1 when the device has the control that LUX_VOLUME_HARDWARE with this
 * configuration drives: the -V control on the card with ALSA, the -V endpoint with ASIO.
 * hardware_volume_min_db and hardware_volume_max_db are the range in dB of the hardware volume
 * control of an Android USB DAC that declares it, and NaN otherwise: hardware_volume can be 1
 * with no range. */
typedef void (*lux_query_fn)(void *context, const char *id, const char *name,
                             const lux_support *supports, size_t count, uint32_t hardware_volume,
                             double hardware_volume_min_db, double hardware_volume_max_db);

/* The version of this interface the library implements: LUX_ABI_VERSION of its build. */
uint32_t lux_abi_version(void);
/* The size in bytes the library gives each structure of this header, in the order they appear,
 * for a binding to compare with its own; *count is how many they are. */
const uint32_t *lux_struct_sizes(size_t *count);
/* The standard PCM rates in Hz, descending; *count is how many they are. */
const uint32_t *lux_standard_rates(size_t *count);
/* The backends of this build, as bits (1 << LUX_BACKEND_*). */
uint32_t lux_backends(void);
/* Nanoseconds on the monotonic clock of the positions. */
uint64_t lux_now_ns(void);
/* Copies the reason of the last failure on this thread into message (NUL-terminated,
 * truncated to capacity) and its native code into *native when not NULL; returns the length
 * of the whole message in bytes. */
size_t lux_last_error(char *message, size_t capacity, int32_t *native);
/* Installs the event callback, or none with NULL, with the log lines up to level. */
void lux_set_event_callback(lux_event_fn callback, void *context, uint32_t level);

/* Calls callback once per output device of this build, in the order -l numbers them.
 * description is NULL when the backend has none. */
int32_t lux_devices(lux_device_fn callback, void *context);
/* The volume controls of config->device: ALSA mixer controls (name, index) of a control
 * device, or with ASIO the WASAPI endpoints with a hardware volume (name, id). */
int32_t lux_mixers(const lux_config *config, lux_mixer_fn callback, void *context);
/* Reads what the device of config takes, without keeping it open, and calls callback once. */
int32_t lux_query(const lux_config *config, lux_query_fn callback, void *context);

/* Opens the device of config exactly as request asks, or refuses. The audio thread starts
 * at once and writes silence until the ring holds frames. An Android driver starts playing
 * once the ring is half full, or 50 ms after the first frames reach it. */
int32_t lux_open(const lux_config *config, const lux_request *request, lux_output **output,
                 lux_opened *opened);
/* Describes the ring of output into *ring; the ring stays valid until lux_close. */
int32_t lux_ring(lux_output *output, lux_ring_info *ring);
/* Reads the latest position and counters of output into *state; a lost output reports its
 * failure in state->lost. */
int32_t lux_status(lux_output *output, lux_state *state);
/* Drops the frames the device has not taken yet: the ring, and the device buffer where the
 * backend drops it; the position and the silence of lux_status start again, the underruns go
 * on counting. The application does not write the ring during the call. */
int32_t lux_flush(lux_output *output);
/* LUX_OK while the output has not been lost; then the failure that lost it, whose message
 * lux_last_error tells; lux_flush, lux_drained and the volume calls answer it too. */
int32_t lux_lost(lux_output *output);
/* Asks the device once whether what the ring holds has left it as a format change needs, and
 * sets *drained to 1 when it has, 0 when not yet. The owner thread answers within one of its
 * turns: an ASIO turn lasts up to 10 ms, and the OSS call that finds at most two turns of
 * audio queued waits in SNDCTL_DSP_SYNC for the rest. ALSA, OSS and WASAPI have drained once
 * the device has played or read it; CoreAudio and ASIO once the frames have played by the
 * time the device gives, failing with LUX_ERR_COMPLETION when that time is unknown; an Android
 * driver once the ring is empty and the device has played every frame handed to it when the
 * drain started. The first call starts the drain, which lasts until the output drains,
 * lux_flush or lux_close: OSS writes only the ring meanwhile. The caller bounds the drain; a
 * failure loses the output. */
int32_t lux_drained(lux_output *output, uint32_t *drained);
/* Whether the player plays: an empty ring counts as an underrun only while it does. */
int32_t lux_set_playing(lux_output *output, uint32_t playing);
/* Sets the hardware volume, gains in 16.16 (0 sets the minimum of the control, the samples
 * stay untouched), and reads the level back into *level when not NULL. A write the device
 * rejects returns LUX_OK with refused set. */
int32_t lux_set_volume(lux_output *output, int32_t left_gain, int32_t right_gain,
                       lux_level *level);
/* The level the control holds now, which becomes the baseline of the changes followed. */
int32_t lux_read_volume(lux_output *output, lux_volume *volume);
/* The level the ALSA -V control holds now, with no output open, which becomes the baseline of
 * the changes followed as with lux_read_volume. The control stays open from the first open of
 * its card with LUX_VOLUME_HARDWARE; LUX_ERR_VOLUME while no control is open, when it does
 * not read back, and on the other backends. */
int32_t lux_device_volume(lux_volume *volume);
/* Stops the audio thread and closes the device. */
void lux_close(lux_output *output);

/* Unix descriptors, for an application that writes the stream to a pipe or socket itself.
 * On Windows they fail with LUX_ERR_UNSUPPORTED. */
/* Sets *duplicate to a new descriptor of the open file description of fd, closed on exec. */
int32_t lux_fd_duplicate(int32_t fd, int32_t *duplicate);
/* Sets *pipe_or_socket to 1 when fd is a pipe (FIFO) or a socket, 0 otherwise. */
int32_t lux_fd_is_pipe_or_socket(int32_t fd, uint32_t *pipe_or_socket);
/* Sets O_NONBLOCK on fd when nonblocking is 1, clears it when 0, keeping the other status
 * flags, and sets *previous, when not NULL, to 1 when O_NONBLOCK was set before the call. The
 * flag belongs to the open file description: every descriptor of it sees the change. */
int32_t lux_fd_set_nonblocking(int32_t fd, uint32_t nonblocking, uint32_t *previous);

/* Android. */
/* Receives one string result of a callback or a function; valid during the call only. */
typedef void (*lux_text_fn)(void *context, const char *text);

/* The Android APIs the library needs, implemented by the application. lux_android_init refuses
 * with LUX_ERR_INVALID a table with a NULL member, and lux_last_error names the member.
 * Each callback with a reply returns 0 with its result in reply, or nonzero after calling
 * reply with why it failed. None runs on an audio thread. The JSON replies have the shapes of
 * the structures of src/android/platform.rs, with camelCase names. */
typedef struct lux_android_callbacks {
    void *context; /* passed first to every callback */
    void *java_vm; /* JavaVM* of the process */
    /* Build, audio properties and direct profiles of the device, as JSON. */
    int32_t (*describe_system)(void *context, lux_text_fn reply, void *reply_context);
    /* Output devices of AudioManager and attached USB audio devices, as JSON. */
    int32_t (*describe_devices)(void *context, lux_text_fn reply, void *reply_context);
    /* AudioTrack.getMinBufferSize, or the error code it returned. */
    int32_t (*min_buffer_size)(void *context, uint32_t rate, int32_t channel_mask,
                               int32_t encoding);
    /* Builds a media AudioTrack routed to device_id. On 0, *track is a JNI global reference to
     * it; the library releases the track and deletes the reference. */
    int32_t (*open_track)(void *context, int32_t device_id, uint32_t rate, int32_t encoding,
                          int32_t channel_mask, int32_t buffer_bytes, uint32_t hw_av_sync,
                          void **track, lux_text_fn reply, void *reply_context);
    /* Probes whether track goes straight to the HAL, as JSON. */
    int32_t (*probe_direct)(void *context, void *track, lux_text_fn reply, void *reply_context);
    /* Sets the bit-perfect mixer attributes of a device for media; *accepted is 1 when Android
     * took them. */
    int32_t (*set_bit_perfect_mixer)(void *context, int32_t device_id, uint32_t rate,
                                     int32_t encoding, int32_t channel_mask, uint32_t *accepted,
                                     lux_text_fn reply, void *reply_context);
    /* The preferred mixer attributes of a device for media as JSON, or "null" when none. */
    int32_t (*preferred_mixer)(void *context, int32_t device_id, lux_text_fn reply,
                               void *reply_context);
    /* Clears the preferred mixer attributes of a device for media: when a bit-perfect track
     * stops, or fails to open after set_bit_perfect_mixer. */
    void (*clear_mixer)(void *context, int32_t device_id);
    /* Routes the routing proxy of an OpenSL ES player, a JNI global reference it keeps, to a
     * device; *routed is 1 when it took the device. */
    int32_t (*route_proxy)(void *context, void *proxy, int32_t device_id, uint32_t *routed,
                           lux_text_fn reply, void *reply_context);
    /* Audio ports and patches of the audio policy as JSON, or "null" from Android 9. */
    int32_t (*audio_routes)(void *context, lux_text_fn reply, void *reply_context);
    /* For lux_android_dump: the output of getprop. */
    int32_t (*system_properties)(void *context, lux_text_fn reply, void *reply_context);
    /* For lux_android_dump: members of the framework audio classes as JSON, or "null" from
     * Android 9. */
    int32_t (*framework_members)(void *context, lux_text_fn reply, void *reply_context);
    /* For lux_android_dump: the readable rows of Settings.System and Settings.Global as JSON. */
    int32_t (*settings)(void *context, lux_text_fn reply, void *reply_context);
    /* Asks the user for the permission to use a USB device. */
    int32_t (*request_usb_permission)(void *context, const char *device_name,
                                      lux_text_fn reply, void *reply_context);
    /* Opens a USB device; *fd is the usbfs descriptor of the connection, open until
     * close_usb_device. */
    int32_t (*open_usb_device)(void *context, const char *device_name, int32_t *fd,
                               lux_text_fn reply, void *reply_context);
    /* Closes the connection whose descriptor open_usb_device returned. */
    void (*close_usb_device)(void *context, int32_t fd);
    /* The outputs or their specifications changed outside a call of the application. */
    void (*outputs_changed)(void *context);
} lux_android_callbacks;

/* Starts the Android drivers on callbacks, which stay valid for the life of the process. A
 * later call reads the outputs again and keeps the callbacks of the first. */
int32_t lux_android_init(const lux_android_callbacks *callbacks);
/* The outputs and the drivers that play on each, as JSON: the "backend" of a driver is a
 * LUX_BACKEND_* code, its "dsdFormats" are LUX_DSD_* codes. */
int32_t lux_android_outputs(lux_text_fn callback, void *context);
/* The specifications of an output, as JSON sections. */
int32_t lux_android_specs(const char *output_id, lux_text_fn callback, void *context);
/* Applies a JSON object whose keys are each optional: "usb", "builtInDac" and
 * "chosen" ({"output", "backend"}; an empty "output" clears the choice). */
int32_t lux_android_configure(const char *json);
/* Asks the user for the permission a USB output needs. */
int32_t lux_android_request_permission(const char *output_id);
/* Replies with the whole state of the drivers as text, a line each. */
int32_t lux_android_dump(lux_text_fn callback, void *context);
/* The git commit and the build of the library. */
int32_t lux_android_version(lux_text_fn callback, void *context);
/* Mutes or unmutes the DAC of an output of LUX_BACKEND_ANDROID_USB that plays a test file
 * (android_test_file). LUX_ERR_VOLUME on the other drivers, LUX_ERR_INVALID when the output plays
 * for the player, whose level lux_set_volume sets, and LUX_ERR_NATIVE when the DAC has no mute
 * control or refuses it. */
int32_t lux_android_set_mute(lux_output *output, uint32_t muted);
/* Sets the hardware volume of the DAC of an output of LUX_BACKEND_ANDROID_USB that plays a test
 * file (android_test_file) to the highest step at or below db, within its range. What the DAC
 * reads back is the hardware volume of lux_android_verify. LUX_ERR_VOLUME on the other drivers,
 * LUX_ERR_INVALID when db is not finite or the output plays for the player, which sets its volume
 * with lux_set_volume, and LUX_ERR_NATIVE when the DAC has no volume control or refuses the
 * level. */
int32_t lux_android_set_volume_db(lux_output *output, double db);
/* What the open driver of an output granted, as JSON; LUX_ERR_INVALID before the driver opens.
 * "certainty" is "bitPerfectGuaranteed", "bitPerfectByAndroid", "bitExactWithGaps", "directToHal"
 * or "mixedOrResampledPossible"; "gaps" counts "lostPackets" and "underruns"; "reasons" are
 * English texts and "facts" pairs of them; "hardwareVolume" is that of a USB DAC, or null. */
int32_t lux_android_verify(lux_output *output, lux_text_fn callback, void *context);

#ifdef __cplusplus
}
#endif

#endif
