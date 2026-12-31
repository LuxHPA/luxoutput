// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

/* Volume test of the ALSA shim over mixer controls of 0.5, 0.75 and 1 dB steps, which convert
 * between a level and a step as alsa-lib does: up with a direction above 0, down otherwise.
 * A standalone Linux program; it includes the shim source to replace the calls on the control. */
#define _POSIX_C_SOURCE 200809L
#include <alsa/asoundlib.h>
#include <stdio.h>

#define HIGHEST 96

/* Hundredths of a dB between two steps, the highest of which is at 0 dB. */
static long step_size;
static long control_steps[2];

static long level_of(long step) { return (step - HIGHEST) * step_size; }

static int control_step(snd_mixer_elem_t *elem, long level, int direction, long *step) {
    (void)elem;
    long above = level - level_of(0);
    if (above < 0) above = 0;
    *step = (above + (direction > 0 ? step_size - 1 : 0)) / step_size;
    if (*step > HIGHEST) *step = HIGHEST;
    return 0;
}
static int control_step_level(snd_mixer_elem_t *elem, long step, long *level) {
    (void)elem;
    *level = level_of(step);
    return 0;
}
static int control_set(snd_mixer_elem_t *elem, snd_mixer_selem_channel_id_t channel, long step) {
    (void)elem;
    control_steps[channel == SND_MIXER_SCHN_FRONT_RIGHT] = step;
    return 0;
}
static int control_raw(snd_mixer_elem_t *elem, snd_mixer_selem_channel_id_t channel, long *step) {
    (void)elem;
    *step = control_steps[channel == SND_MIXER_SCHN_FRONT_RIGHT];
    return 0;
}
static int control_level(snd_mixer_elem_t *elem, snd_mixer_selem_channel_id_t channel, long *level) {
    control_raw(elem, channel, level);
    return control_step_level(elem, *level, level);
}
static int control_switch(snd_mixer_elem_t *elem) {
    (void)elem;
    return 0;
}

#define snd_mixer_selem_ask_playback_dB_vol control_step
#define snd_mixer_selem_ask_playback_vol_dB control_step_level
#define snd_mixer_selem_set_playback_volume control_set
#define snd_mixer_selem_get_playback_dB control_level
#define snd_mixer_selem_get_playback_volume control_raw
#define snd_mixer_selem_has_playback_switch control_switch
#include "../native/alsa_shim.c"

/* Whether a request for the levels lowest..=highest leaves the control on `step`. */
static int takes(player_mixer *mixer, long lowest, long highest, long step) {
    int64_t level[2], raw[2];
    int mute, write_error;
    player_levels asked = { lowest, highest }, top = { 0, 0 };
    int status = player_mixer_set(mixer, asked, top, level, raw, &mute, &write_error);
    if (!status && !write_error && raw[0] == step && raw[1] == HIGHEST) return 1;
    fprintf(stderr, "%ld..=%ld asked by %ld: step %lld, not %ld\n",
            lowest, highest, step_size, (long long)raw[0], step);
    return 0;
}

int main(void) {
    static const long SIZES[] = { 50, 75, 100 };
    for (size_t index = 0; index < sizeof SIZES / sizeof *SIZES; ++index) {
        step_size = SIZES[index];
        player_mixer mixer = {
            .elem = (snd_mixer_elem_t *)control_steps,
            .info = { .raw_max = HIGHEST, .db_min = level_of(0), .db = 1, .stereo = 1 },
        };
        for (long step = 0; step <= HIGHEST; ++step) {
            long level = level_of(step);
            if (!takes(&mixer, level, level, step) || !takes(&mixer, level - 1, level + 3, step)) return 1;
            /* Between two steps the lower one; several steps on the levels, the lowest. */
            if (step < HIGHEST && (!takes(&mixer, level + 1, level + 4, step) ||
                                   !takes(&mixer, level, level + step_size, step))) return 1;
        }
    }
    return 0;
}
