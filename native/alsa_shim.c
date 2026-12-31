// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

/* C layer of the ALSA output (src/output/alsa_sys.rs): PCM open and I/O,
   mixer controls, device listing and the library error handler. Built against
   the alsa-lib headers, so every ALSA layout and constant comes from them. */
#define _POSIX_C_SOURCE 200809L
#include <alloca.h>
#include <alsa/asoundlib.h>
#include <errno.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <limits.h>
#include <malloc.h>
#include <poll.h>
#include <sched.h>
#include <sys/mman.h>

typedef struct {
    uint32_t rate, format, mmap, hardware;
    uint64_t buffer, period;
    int32_t card;
    uint32_t device, subdevice;
} player_alsa_opened;
typedef struct {
    snd_pcm_t *pcm;
    snd_pcm_uframes_t offset, frames;
    const snd_pcm_channel_area_t *areas;
    int mapped;
} player_alsa;
typedef struct { int64_t raw_min, raw_max, db_min, db_max; uint32_t db, stereo; } player_mixer_info;
typedef struct { snd_mixer_t *handle; snd_mixer_elem_t *elem; player_mixer_info info; } player_mixer;

/* Format codes shared with format_code in src/output/alsa/device.rs; 10-12 are
   DoP in the PCM container of 1-3. */
static snd_pcm_format_t format_of(uint32_t code) {
    switch (code) {
    case 1: case 10: return SND_PCM_FORMAT_S32_LE;
    case 2: case 11: return SND_PCM_FORMAT_S24_LE;
    case 3: case 12: return SND_PCM_FORMAT_S24_3LE;
    case 4: return SND_PCM_FORMAT_S16_LE;
    case 5: return SND_PCM_FORMAT_DSD_U8;
    case 6: return SND_PCM_FORMAT_DSD_U16_LE;
    case 7: return SND_PCM_FORMAT_DSD_U16_BE;
    case 8: return SND_PCM_FORMAT_DSD_U32_LE;
    case 9: return SND_PCM_FORMAT_DSD_U32_BE;
    default: return SND_PCM_FORMAT_UNKNOWN;
    }
}

int player_alsa_open(const char *name, uint32_t rate, uint32_t format,
        uint32_t io, uint32_t exclusive, uint32_t buffer_time,
        uint64_t buffer_value, uint32_t period_count, uint64_t period_value,
        player_alsa **result, player_alsa_opened *opened) {
    *result = NULL;
    snd_pcm_format_t fmt = format_of(format);
    if (fmt == SND_PCM_FORMAT_UNKNOWN || !rate || io > 2) return -EINVAL;
    player_alsa *s = calloc(1, sizeof(*s));
    if (!s) return -ENOMEM;
    int err = snd_pcm_open(&s->pcm, name, SND_PCM_STREAM_PLAYBACK,
        SND_PCM_NONBLOCK | SND_PCM_NO_AUTO_RESAMPLE | SND_PCM_NO_AUTO_CHANNELS | SND_PCM_NO_AUTO_FORMAT);
    if (err < 0) { free(s); return err; }
    int hw = snd_pcm_type(s->pcm) == SND_PCM_TYPE_HW;
    if (exclusive && !hw) { err = -ENOTSUP; goto fail; }
    snd_pcm_hw_params_t *p;
    snd_pcm_hw_params_alloca(&p);
    if ((err = snd_pcm_hw_params_any(s->pcm, p)) < 0) goto fail;
    /* alsa-lib converts no rate: a plug PCM links its rate to its slave's, so
       plughw opens at the rates of the hardware only and a dmix, alone or
       behind plug, at its mixer rate only. */
    if ((err = snd_pcm_hw_params_set_rate_resample(s->pcm, p, 0)) < 0) goto fail;
    if ((err = snd_pcm_hw_params_set_rate(s->pcm, p, rate, 0)) < 0) goto fail;
    int mmap = io != 1;
    if (mmap && (err = snd_pcm_hw_params_set_access(s->pcm, p, SND_PCM_ACCESS_MMAP_INTERLEAVED)) < 0) {
        if (io == 2) goto fail; /* io 2 is mmap only */
        mmap = 0;
    }
    if (!mmap && (err = snd_pcm_hw_params_set_access(s->pcm, p, SND_PCM_ACCESS_RW_INTERLEAVED)) < 0) goto fail;
    if ((err = snd_pcm_hw_params_set_format(s->pcm, p, fmt)) < 0) goto fail;
    if ((err = snd_pcm_hw_params_set_channels(s->pcm, p, 2)) < 0) goto fail;
    /* As R2: the period request (count or frames), then the buffer request (time in
       ms or frames). */
    if (period_count) {
        if (period_value > UINT_MAX) { err = -EINVAL; goto fail; }
        unsigned value = (unsigned)period_value;
        err = snd_pcm_hw_params_set_periods_near(s->pcm, p, &value, NULL);
    } else {
        if (period_value > ULONG_MAX) { err = -EINVAL; goto fail; }
        snd_pcm_uframes_t value = (snd_pcm_uframes_t)period_value;
        err = snd_pcm_hw_params_set_period_size_near(s->pcm, p, &value, NULL);
    }
    if (err < 0) goto fail;
    if (buffer_time) {
        if (buffer_value > UINT_MAX / 1000) { err = -EINVAL; goto fail; }
        unsigned value = (unsigned)buffer_value * 1000;
        err = snd_pcm_hw_params_set_buffer_time_near(s->pcm, p, &value, NULL);
    } else {
        if (buffer_value > ULONG_MAX) { err = -EINVAL; goto fail; }
        snd_pcm_uframes_t value = (snd_pcm_uframes_t)buffer_value;
        err = snd_pcm_hw_params_set_buffer_size_near(s->pcm, p, &value);
    }
    if (err < 0) goto fail;
    if ((err = snd_pcm_hw_params(s->pcm, p)) < 0) goto fail;
    /* Read back the configuration actually installed. */
    if ((err = snd_pcm_hw_params_current(s->pcm, p)) < 0) goto fail;
    unsigned actual_rate, channels;
    snd_pcm_format_t actual_format;
    snd_pcm_access_t access;
    snd_pcm_uframes_t buffer, period;
    if ((err = snd_pcm_hw_params_get_rate(p, &actual_rate, NULL)) < 0) goto fail;
    if ((err = snd_pcm_hw_params_get_channels(p, &channels)) < 0) goto fail;
    if ((err = snd_pcm_hw_params_get_format(p, &actual_format)) < 0) goto fail;
    if ((err = snd_pcm_hw_params_get_access(p, &access)) < 0) goto fail;
    if ((err = snd_pcm_hw_params_get_buffer_size(p, &buffer)) < 0) goto fail;
    if ((err = snd_pcm_hw_params_get_period_size(p, &period, NULL)) < 0) goto fail;
    if (actual_rate != rate || channels != 2 || actual_format != fmt || !buffer || !period ||
        access != (mmap ? SND_PCM_ACCESS_MMAP_INTERLEAVED : SND_PCM_ACCESS_RW_INTERLEAVED)) { err = -EINVAL; goto fail; }
    snd_pcm_sw_params_t *sw;
    snd_pcm_sw_params_alloca(&sw);
    if ((err = snd_pcm_sw_params_current(s->pcm, sw)) < 0) goto fail;
    if ((err = snd_pcm_sw_params_set_avail_min(s->pcm, sw, period)) < 0) goto fail;
    if ((err = snd_pcm_sw_params_set_start_threshold(s->pcm, sw, buffer)) < 0) goto fail;
    if ((err = snd_pcm_sw_params(s->pcm, sw)) < 0) goto fail;
    if ((err = snd_pcm_prepare(s->pcm)) < 0) goto fail;
    snd_pcm_info_t *info;
    snd_pcm_info_alloca(&info);
    if ((err = snd_pcm_info(s->pcm, info)) < 0) goto fail;
    *opened = (player_alsa_opened){ actual_rate, format, (uint32_t)mmap, (uint32_t)hw, buffer, period,
        snd_pcm_info_get_card(info), snd_pcm_info_get_device(info), snd_pcm_info_get_subdevice(info) };
    *result = s;
    return 0;
fail:
    snd_pcm_close(s->pcm);
    free(s);
    return err;
}

/* Formats of player_alsa_query, in the order of QUERY_FORMATS in
   src/output/alsa_sys.rs: eight PCM samples, then the five native DSD words. */
static const snd_pcm_format_t query_formats[] = {
    SND_PCM_FORMAT_S16_LE, SND_PCM_FORMAT_S16_BE, SND_PCM_FORMAT_S24_3LE, SND_PCM_FORMAT_S24_3BE,
    SND_PCM_FORMAT_S24_LE, SND_PCM_FORMAT_S32_LE, SND_PCM_FORMAT_S32_BE, SND_PCM_FORMAT_FLOAT_LE,
    SND_PCM_FORMAT_DSD_U8, SND_PCM_FORMAT_DSD_U16_LE, SND_PCM_FORMAT_DSD_U16_BE,
    SND_PCM_FORMAT_DSD_U32_LE, SND_PCM_FORMAT_DSD_U32_BE,
};
#define QUERY_FORMATS (sizeof query_formats / sizeof *query_formats)
typedef struct {
    uint32_t hardware;
    int32_t card;
    char card_name[128];
    char pcm_name[128];
    /* Per format: bit i set when rate i of its list opens, then the rate range
       in frames per second, zero when the format does not open. */
    uint32_t rates[QUERY_FORMATS];
    uint32_t rate_min[QUERY_FORMATS], rate_max[QUERY_FORMATS];
} player_alsa_query_result;

/* Reads what the PCM takes in stereo without resampling: each format of
   query_formats, its rate range and, of pcm_rates (PCM formats) or dsd_rates
   (DSD bit rates per channel, DSD formats), the ones that open. Opens the PCM
   nonblocking and closes it before returning; installs no configuration. */
int player_alsa_query(const char *name, const uint32_t *pcm_rates, uint32_t pcm_count,
        const uint32_t *dsd_rates, uint32_t dsd_count, player_alsa_query_result *out) {
    memset(out, 0, sizeof(*out));
    out->card = -1;
    if (pcm_count > 32 || dsd_count > 32) return -EINVAL;
    snd_pcm_t *pcm;
    int err = snd_pcm_open(&pcm, name, SND_PCM_STREAM_PLAYBACK,
        SND_PCM_NONBLOCK | SND_PCM_NO_AUTO_RESAMPLE | SND_PCM_NO_AUTO_CHANNELS | SND_PCM_NO_AUTO_FORMAT);
    if (err < 0) return err;
    out->hardware = snd_pcm_type(pcm) == SND_PCM_TYPE_HW;
    snd_pcm_info_t *info;
    snd_pcm_info_alloca(&info);
    if (snd_pcm_info(pcm, info) >= 0) {
        out->card = snd_pcm_info_get_card(info);
        const char *pcm_name = snd_pcm_info_get_name(info);
        if (pcm_name) snprintf(out->pcm_name, sizeof out->pcm_name, "%s", pcm_name);
        char *card_name = NULL;
        if (out->card >= 0 && snd_card_get_name(out->card, &card_name) >= 0 && card_name) {
            snprintf(out->card_name, sizeof out->card_name, "%s", card_name);
            free(card_name);
        }
    }
    snd_pcm_hw_params_t *any, *format;
    snd_pcm_hw_params_alloca(&any);
    snd_pcm_hw_params_alloca(&format);
    if ((err = snd_pcm_hw_params_any(pcm, any)) < 0 ||
        (err = snd_pcm_hw_params_set_rate_resample(pcm, any, 0)) < 0 ||
        (err = snd_pcm_hw_params_set_channels(pcm, any, 2)) < 0) {
        snd_pcm_close(pcm);
        return err;
    }
    for (uint32_t f = 0; f < QUERY_FORMATS; ++f) {
        snd_pcm_hw_params_copy(format, any);
        if (snd_pcm_hw_params_set_format(pcm, format, query_formats[f]) < 0) continue;
        unsigned min = 0, max = 0;
        if (snd_pcm_hw_params_get_rate_min(format, &min, NULL) < 0 ||
            snd_pcm_hw_params_get_rate_max(format, &max, NULL) < 0) continue;
        out->rate_min[f] = min;
        out->rate_max[f] = max;
        int dsd = f >= 8;
        /* A DSD frame carries the word width in bits per channel. */
        unsigned bits = dsd ? (unsigned)snd_pcm_format_physical_width(query_formats[f]) : 1;
        const uint32_t *rates = dsd ? dsd_rates : pcm_rates;
        uint32_t count = dsd ? dsd_count : pcm_count;
        for (uint32_t i = 0; i < count; ++i) {
            if (rates[i] % bits) continue;
            if (snd_pcm_hw_params_test_rate(pcm, format, rates[i] / bits, 0) == 0) out->rates[f] |= 1u << i;
        }
    }
    snd_pcm_close(pcm);
    return 0;
}

/* Releases any mapped area, drops the queue and closes the PCM. */
void player_alsa_close(player_alsa *s) {
    if (!s) return;
    if (s->mapped) snd_pcm_mmap_commit(s->pcm, s->offset, 0);
    snd_pcm_drop(s->pcm);
    snd_pcm_close(s->pcm);
    free(s);
}
int64_t player_alsa_avail(player_alsa *s) { return snd_pcm_avail_update(s->pcm); }
int player_alsa_prepare(player_alsa *s) { return snd_pcm_prepare(s->pcm); }
int player_alsa_resume(player_alsa *s) { return snd_pcm_resume(s->pcm); }
int player_alsa_start(player_alsa *s) { return snd_pcm_start(s->pcm); }
/* As R2 on Linux: locks the process memory and keeps the allocator from returning or
   mapping it, so the output thread takes no page faults on what it has used. Each page is
   locked at its first use: at once, the stacks of the .NET threads alone would take
   150 MB. */
int player_alsa_lock_memory(void) {
    mallopt(M_TRIM_THRESHOLD, -1);
    mallopt(M_MMAP_MAX, 0);
    return mlockall(MCL_CURRENT | MCL_FUTURE | MCL_ONFAULT) < 0 ? -errno : 0;
}
int player_alsa_priority(uint32_t priority) {
    struct sched_param p = { .sched_priority = (int)priority };
    return sched_setscheduler(0, SCHED_FIFO, &p) < 0 ? -errno : 0;
}
/* 0 when prepared, 1 when running, a negative errno for the other states. */
int player_alsa_state(player_alsa *s) {
    switch (snd_pcm_state(s->pcm)) {
    case SND_PCM_STATE_PREPARED: return 0;
    case SND_PCM_STATE_RUNNING: return 1;
    case SND_PCM_STATE_XRUN: return -EPIPE;
    case SND_PCM_STATE_SUSPENDED: return -ESTRPIPE;
    case SND_PCM_STATE_DISCONNECTED: return -ENODEV;
    default: return -EIO;
    }
}
/* Delay in frames while running; -EAGAIN in any other state. */
int player_alsa_status(player_alsa *s, int64_t *delay) {
    snd_pcm_status_t *status;
    snd_pcm_status_alloca(&status);
    int err = snd_pcm_status(s->pcm, status);
    if (err < 0) return err;
    if (snd_pcm_status_get_state(status) != SND_PCM_STATE_RUNNING) return -EAGAIN;
    *delay = snd_pcm_status_get_delay(status);
    return 0;
}
int64_t player_alsa_write(player_alsa *s, const void *bytes, uint64_t frames) {
    if (frames > ULONG_MAX) return -EINVAL;
    return snd_pcm_writei(s->pcm, bytes, (snd_pcm_uframes_t)frames);
}
int player_alsa_begin(player_alsa *s, uint64_t requested, uint64_t *frames) {
    if (s->mapped || requested > ULONG_MAX) return -EINVAL;
    s->frames = (snd_pcm_uframes_t)requested;
    int err = snd_pcm_mmap_begin(s->pcm, &s->areas, &s->offset, &s->frames);
    if (err < 0) return err;
    s->mapped = 1;
    *frames = s->frames;
    return 0;
}
/* Copies interleaved frames into the area mapped by player_alsa_begin and
   commits them. Only byte-aligned interleaved stereo areas are accepted: any
   other layout releases the mapping and returns -EINVAL. */
int64_t player_alsa_mmap_write(player_alsa *s, const void *bytes, uint64_t frames, uint32_t width) {
    if (!s->mapped || frames > s->frames || !width || width > 4) return -EINVAL;
    const snd_pcm_channel_area_t *a = s->areas;
    if (!a || !a[0].addr || a[0].addr != a[1].addr || a[0].first % 8 ||
        a[0].step != width * 16 || a[1].step != width * 16 ||
        a[1].first != a[0].first + width * 8 ||
        s->offset > (SIZE_MAX - a[0].first / 8) / (width * 2) ||
        frames > SIZE_MAX / (width * 2)) {
        snd_pcm_mmap_commit(s->pcm, s->offset, 0);
        s->mapped = 0;
        return -EINVAL;
    }
    size_t offset = a[0].first / 8 + (size_t)s->offset * width * 2;
    size_t length = (size_t)frames * width * 2;
    if (offset > SIZE_MAX - length) {
        snd_pcm_mmap_commit(s->pcm, s->offset, 0); s->mapped = 0; return -EINVAL;
    }
    memcpy((uint8_t *)a[0].addr + offset, bytes, length);
    snd_pcm_sframes_t n = snd_pcm_mmap_commit(s->pcm, s->offset, (snd_pcm_uframes_t)frames);
    s->mapped = 0;
    return n;
}
void player_alsa_cancel_map(player_alsa *s) {
    if (s->mapped) { snd_pcm_mmap_commit(s->pcm, s->offset, 0); s->mapped = 0; }
}

/* A removed control is freed by alsa-lib after this callback: the mixer forgets it. */
static int mixer_elem_event(snd_mixer_elem_t *elem, unsigned int mask) {
    if (mask == SND_CTL_EVENT_MASK_REMOVE) ((player_mixer *)snd_mixer_elem_get_callback_private(elem))->elem = NULL;
    return 0;
}
int player_mixer_open(const char *device, const char *name, uint32_t index,
        player_mixer **result, player_mixer_info *info) {
    *result = NULL;
    player_mixer *m = calloc(1, sizeof(*m));
    if (!m) return -ENOMEM;
    int err = snd_mixer_open(&m->handle, 0);
    if (err < 0) { free(m); return err; }
    if ((err = snd_mixer_attach(m->handle, device)) < 0) goto fail;
    if ((err = snd_mixer_selem_register(m->handle, NULL, NULL)) < 0) goto fail;
    if ((err = snd_mixer_load(m->handle)) < 0) goto fail;
    snd_mixer_selem_id_t *id;
    snd_mixer_selem_id_alloca(&id);
    snd_mixer_selem_id_set_name(id, name);
    snd_mixer_selem_id_set_index(id, index);
    m->elem = snd_mixer_find_selem(m->handle, id);
    if (!m->elem || !snd_mixer_selem_has_playback_volume(m->elem)) { err = -ENOENT; goto fail; }
    long min, max;
    if ((err = snd_mixer_selem_get_playback_volume_range(m->elem, &min, &max)) < 0) goto fail;
    m->info.raw_min = min; m->info.raw_max = max;
    if (snd_mixer_selem_get_playback_dB_range(m->elem, &min, &max) >= 0 && max > min && max - min >= 1000) {
        m->info.db = 1; m->info.db_min = min; m->info.db_max = max;
    }
    m->info.stereo = snd_mixer_selem_has_playback_channel(m->elem, SND_MIXER_SCHN_FRONT_RIGHT) &&
        !snd_mixer_selem_has_playback_volume_joined(m->elem);
    snd_mixer_elem_set_callback_private(m->elem, m);
    snd_mixer_elem_set_callback(m->elem, mixer_elem_event);
    *info = m->info; *result = m;
    return 0;
fail:
    snd_mixer_close(m->handle); free(m); return err;
}
void player_mixer_close(player_mixer *m) { if (m) { snd_mixer_close(m->handle); free(m); } }
/* Reads the level per channel, in hundredths of a dB on a control with a dB
 * scale and in raw steps otherwise, the raw steps, and the switch (1 when it is
 * off, 0 without a switch). Every read runs; the first error is returned. */
int player_mixer_get(player_mixer *m, int64_t *level, int64_t *raw, int *mute) {
    if (!m->elem) return -ENODEV;
    int first = 0, err;
    for (int i = 0; i < (m->info.stereo ? 2 : 1); ++i) {
        long value = 0, steps = 0;
        snd_mixer_selem_channel_id_t ch = i ? SND_MIXER_SCHN_FRONT_RIGHT : SND_MIXER_SCHN_FRONT_LEFT;
        if ((err = snd_mixer_selem_get_playback_volume(m->elem, ch, &steps)) < 0 && !first) first = err;
        if (!m->info.db) value = steps;
        else if ((err = snd_mixer_selem_get_playback_dB(m->elem, ch, &value)) < 0 && !first) first = err;
        level[i] = value; raw[i] = steps;
    }
    if (!m->info.stereo) { level[1] = level[0]; raw[1] = raw[0]; }
    *mute = 0;
    if (snd_mixer_selem_has_playback_switch(m->elem)) {
        int on = 1;
        if ((err = snd_mixer_selem_get_playback_switch(m->elem, SND_MIXER_SCHN_FRONT_LEFT, &on)) < 0 && !first) first = err;
        *mute = !on;
    }
    return first;
}
/* The levels a channel may take: hundredths of a dB on a control with a dB scale,
 * otherwise one raw step. */
typedef struct player_levels { int64_t lowest, highest; } player_levels;
static int in_long(player_levels asked) { return asked.lowest >= LONG_MIN && asked.highest <= LONG_MAX; }
/* Writes the lowest step of a control with a dB scale on a level asked for,
 * otherwise the highest step below them. */
static int mixer_set_db(snd_mixer_elem_t *elem, snd_mixer_selem_channel_id_t ch, player_levels asked) {
    long step, level;
    int err = snd_mixer_selem_ask_playback_dB_vol(elem, (long)asked.lowest, 1, &step);
    if (err >= 0) err = snd_mixer_selem_ask_playback_vol_dB(elem, step, &level);
    if (err >= 0 && level > asked.highest)
        err = snd_mixer_selem_ask_playback_dB_vol(elem, (long)asked.lowest, -1, &step);
    return err < 0 ? err : snd_mixer_selem_set_playback_volume(elem, ch, step);
}
/* As R2's set_mixer: each channel is written, then the playback switch is
 * turned on. A rejected write goes to *write_error and the readback of
 * player_mixer_get still runs; the return value is the first read error. */
int player_mixer_set(player_mixer *m, player_levels left, player_levels right,
        int64_t *level, int64_t *raw, int *actual_mute, int *write_error) {
    if (!m->elem) return -ENODEV;
    if ((!m->info.stereo && left.lowest != right.lowest) || !in_long(left) || !in_long(right)) return -EINVAL;
    int err;
    *write_error = 0;
    for (int i = 0; i < (m->info.stereo ? 2 : 1); ++i) {
        snd_mixer_selem_channel_id_t ch = i ? SND_MIXER_SCHN_FRONT_RIGHT : SND_MIXER_SCHN_FRONT_LEFT;
        player_levels asked = i ? right : left;
        if (m->info.db) err = mixer_set_db(m->elem, ch, asked);
        else err = snd_mixer_selem_set_playback_volume(m->elem, ch, (long)asked.lowest);
        if (err < 0 && !*write_error) *write_error = err;
    }
    if (snd_mixer_selem_has_playback_switch(m->elem) &&
        (err = snd_mixer_selem_set_playback_switch_all(m->elem, 1)) < 0 && !*write_error) *write_error = err;
    return player_mixer_get(m, level, raw, actual_mute);
}
/* Handles the events queued on the mixer without waiting: 1 when there were
 * some, 0 when none, or a negative error. */
int player_mixer_events(player_mixer *m) {
    if (!m->elem) return -ENODEV;
    int count = snd_mixer_poll_descriptors_count(m->handle);
    if (count <= 0) return count;
    struct pollfd *fds = alloca(sizeof(*fds) * (size_t)count);
    int err = snd_mixer_poll_descriptors(m->handle, fds, (unsigned)count);
    if (err < 0) return err;
    if (poll(fds, (nfds_t)err, 0) < 0) return errno == EINTR ? 0 : -errno;
    unsigned short revents = 0;
    if ((err = snd_mixer_poll_descriptors_revents(m->handle, fds, (unsigned)count, &revents)) < 0) return err;
    if (!(revents & (POLLIN | POLLERR | POLLHUP))) return 0;
    if ((err = snd_mixer_handle_events(m->handle)) < 0) return err;
    return m->elem ? 1 : -ENODEV;
}

/* As R2's alsa_error_handler: library messages go to the player log, whose
 * output filter keeps err == 0 at info and the others at debug. */
typedef void (*player_alsa_sink)(int, const char *);
static player_alsa_sink alsa_sink;
static void alsa_error_handler(const char *file, int line, const char *function, int err,
                               const char *fmt, ...) {
    (void)file;
    player_alsa_sink sink = alsa_sink;
    if (!sink) return;
    char message[512];
    int n = snprintf(message, sizeof message, "ALSA %s:%d ", function ? function : "?", line);
    if (n < 0) return;
    if ((size_t)n < sizeof message) {
        va_list args;
        va_start(args, fmt);
        vsnprintf(message + n, sizeof message - (size_t)n, fmt, args);
        va_end(args);
    }
    sink(err, message);
}
void player_alsa_log(player_alsa_sink sink) {
    alsa_sink = sink;
    snd_lib_error_set_handler(sink ? (snd_lib_error_handler_t)alsa_error_handler : NULL);
}

/* With mixer_device, emits its playback volume controls; otherwise the
   playback PCM names with their description. A nonzero emit stops the listing
   with -EOVERFLOW. */
typedef int (*player_list)(void *, const char *, const char *, uint32_t);
int player_alsa_list(player_list emit, void *context, const char *mixer_device) {
    if (mixer_device) {
        snd_mixer_t *m;
        int err = snd_mixer_open(&m, 0);
        if (err < 0) return err;
        if ((err = snd_mixer_attach(m, mixer_device)) >= 0 &&
            (err = snd_mixer_selem_register(m, NULL, NULL)) >= 0 && (err = snd_mixer_load(m)) >= 0) {
            for (snd_mixer_elem_t *e = snd_mixer_first_elem(m); e; e = snd_mixer_elem_next(e)) {
                if (snd_mixer_selem_has_playback_volume(e) &&
                    emit(context, snd_mixer_selem_get_name(e), "", snd_mixer_selem_get_index(e))) { err = -EOVERFLOW; break; }
            }
        }
        snd_mixer_close(m); return err;
    }
    void **hints;
    int err = snd_device_name_hint(-1, "pcm", &hints);
    if (err < 0) return err;
    for (void **p = hints; *p; ++p) {
        char *name = snd_device_name_get_hint(*p, "NAME");
        char *desc = snd_device_name_get_hint(*p, "DESC");
        char *io = snd_device_name_get_hint(*p, "IOID");
        int full = name && (!io || strcmp(io, "Input")) && emit(context, name, desc ? desc : "", 0);
        free(name); free(desc); free(io);
        if (full) { err = -EOVERFLOW; break; }
    }
    snd_device_name_free_hint(hints); return err;
}
