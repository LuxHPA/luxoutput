// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

/* ABI between asio_shim.cpp and the ASIO output in src/output/asio/sys.rs. */
#ifndef PLAYER_ASIO_SHIM_H
#define PLAYER_ASIO_SHIM_H
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
#define PLAYER_ASIO_NOEXCEPT noexcept
extern "C" {
#else
#define PLAYER_ASIO_NOEXCEPT
#endif
/* The output latency is in the units of player_asio_opened; resync is nonzero on the
   first callback after the driver asked to resync. */
typedef struct {
  uint64_t sample_position;
  uint64_t system_ns;
  uint32_t flags;
  uint32_t priming;
  uint32_t output_latency;
  uint32_t resync;
} player_asio_time;
typedef struct {
  int32_t sample_type;
  uint32_t frames;
  uint32_t native_samples;
  uint32_t sample_bytes;
  uint32_t output_latency;
  uint32_t output_ready;
} player_asio_opened;
/* Bit n of the rate mask marks the n-th DSD bit rate passed. The sample type is -1
   when the driver has no two outputs in DSD mode. */
typedef struct {
  uint32_t dsd_rates;
  int32_t dsd_type;
  uint16_t name[128];
} player_asio_query_result;
/* How far an open went: the last step reached, and the buffer sizes the driver
   declared with the size the buffers were created with (0 when none). */
typedef struct {
  int32_t step;
  int32_t minimum;
  int32_t maximum;
  int32_t preferred;
  int32_t granularity;
  int32_t chosen;
} player_asio_open_report;
typedef int32_t (*player_asio_render)(void *, void *, void *, const player_asio_time *);
/* Opening thread only, in a COM STA. A non-null result must be closed, even when
   *error is nonzero.
   The buffer size is a multiple of the given alignment, in driver samples, and
   suits the given latency in microseconds, 0 for the default. */
void *player_asio_open(const uint16_t *, void *, void *, uint32_t, uint32_t, uint32_t,
                      uint32_t, player_asio_render, void *, player_asio_opened *, player_asio_open_report *,
                      int32_t *) PLAYER_ASIO_NOEXCEPT;
/* Calling thread in a COM STA, while no stream has the driver open. At most 32 DSD
   bit rates. 0: *out holds the result. */
int32_t player_asio_query(const uint16_t *, void *, const uint32_t *, uint32_t,
                          player_asio_query_result *) PLAYER_ASIO_NOEXCEPT;
int32_t player_asio_start(void *) PLAYER_ASIO_NOEXCEPT;
/* Owner thread only: the fault posted, 0 for none. Reads the latencies again when the
   driver announced a change, and stores the output latency in *latency, in the units
   of player_asio_opened. */
int32_t player_asio_poll(void *, uint32_t *) PLAYER_ASIO_NOEXCEPT;
/* 0: released. 1: callbacks still running, call again. Negative: released after a
   failed teardown step. */
int32_t player_asio_close(void *) PLAYER_ASIO_NOEXCEPT;
#ifdef __cplusplus
}
#endif
#endif
