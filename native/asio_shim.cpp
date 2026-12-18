// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

// ASIO host of the output (src/output/asio/sys.rs): loads one IASIO driver through COM, opens its
// first two output channels and calls the Rust render function from the
// driver's buffer callbacks.
#include <windows.h>
#include <atomic>
#include <cstddef>
#include <cstring>
#include <initializer_list>
#include <new>
#include "asio_shim.h"
#pragma pack(push, 4)
#include "iasiodrv.h"
#pragma pack(pop)

static_assert(sizeof(long) == 4 && sizeof(void *) == 8, "ASIO Windows 64 ABI");
static_assert(sizeof(AsioTimeInfo) == 48 && offsetof(AsioTimeInfo, flags) == 32, "time info ABI");
static_assert(sizeof(ASIOTimeCode) == 84 && sizeof(ASIOTime) == 148, "time ABI");
static_assert(offsetof(ASIOTime, timeInfo) == 16 && offsetof(ASIOTime, timeCode) == 64, "time offsets");
static_assert(sizeof(ASIOIoFormat) == 512 && offsetof(ASIOIoFormat, future) == 4, "io ABI");
static_assert(sizeof(player_asio_time) == 32 && offsetof(player_asio_time, flags) == 16, "own time ABI");
static_assert(sizeof(player_asio_opened) == 24, "own opened ABI");
static_assert(sizeof(player_asio_open_report) == 24, "own open report ABI");
static_assert(sizeof(player_asio_query_result) == 264 && offsetof(player_asio_query_result, name) == 8,
              "own query ABI");
static_assert(std::atomic<uint64_t>::is_always_lock_free, "callback gates must be lock-free");

namespace {
constexpr uint64_t closed = uint64_t(1) << 63;
struct Gate {
  std::atomic<uint64_t> state{closed};
  bool enter() noexcept {
    uint64_t s = state.load(std::memory_order_acquire);
    for (unsigned i = 0; i < 64; ++i) {
      if ((s & closed) || s == closed - 1) return false;
      if (state.compare_exchange_weak(s, s + 1, std::memory_order_acq_rel)) return true;
    }
    return false;
  }
  void leave() noexcept { state.fetch_sub(1, std::memory_order_release); }
  void shut() noexcept { state.fetch_or(closed, std::memory_order_acq_rel); }
  bool empty() const noexcept { return (state.load(std::memory_order_acquire) & ~closed) == 0; }
  void open() noexcept { state.store(0, std::memory_order_release); }
};
struct Admission {
  Gate &gate;
  const bool held;
  explicit Admission(Gate &g) noexcept : gate(g), held(g.enter()) {}
  ~Admission() noexcept { if (held) gate.leave(); }
  Admission(const Admission &) = delete;
  Admission &operator=(const Admission &) = delete;
};
// Static, so a late driver callback never touches freed memory: a callback
// enters a gate before it loads any pointer.
Gate context_gate, audio_gate;
std::atomic<bool> claimed{false}, executing{false}, starting{false};
std::atomic<int32_t> fault{0};
// Driver requests served later, outside asioMessage, by the callback and the owner:
// a resync re-anchors the position, changed latencies are read again.
std::atomic<bool> resync{false}, latencies_changed{false};
// Output latency in the units of player_asio_opened, and the buffer half being
// rendered (-1 for none).
std::atomic<uint32_t> latency{0};
std::atomic<long> rendering{-1};
constexpr int32_t exception_fault = -10;
struct Execution {
  const bool held = !executing.exchange(true, std::memory_order_acq_rel);
  ~Execution() noexcept { if (held) executing.store(false, std::memory_order_release); }
  Execution() noexcept = default;
  Execution(const Execution &) = delete;
  Execution &operator=(const Execution &) = delete;
};
struct Starting {
  Starting() noexcept { starting.store(true, std::memory_order_release); }
  ~Starting() noexcept { starting.store(false, std::memory_order_release); }
  Starting(const Starting &) = delete;
  Starting &operator=(const Starting &) = delete;
};
struct Context {
  IASIO *driver = nullptr;
  ASIOBufferInfo buffers[2]{};
  ASIOCallbacks callbacks{};
  player_asio_render render = nullptr;
  void *user = nullptr;
  HANDLE wake = nullptr;
  // Bytes of one channel of one buffer half, and the byte of silence.
  size_t extent = 0;
  unsigned char silence = 0;
  bool created = false, started = false, ready = false, dsd = false;
  int stage = 0;
  int32_t failed = 0;
};
std::atomic<Context *> current{nullptr};
static_assert(std::atomic<Context *>::is_always_lock_free &&
              std::atomic<bool>::is_always_lock_free &&
              std::atomic<int32_t>::is_always_lock_free && std::atomic<uint32_t>::is_always_lock_free &&
              std::atomic<long>::is_always_lock_free, "callback atomics must be lock-free");
// Posts a fault and wakes the owner. Callers hold context admission or own the context.
void fail(int32_t code) noexcept {
  fault.store(code, std::memory_order_release);
  if (Context *c = current.load(std::memory_order_acquire)) SetEvent(c->wake);
}
int32_t poison(Context *c) noexcept {
  // After an open that threw, admit no audio; close still releases the driver.
  audio_gate.shut();
  c->failed = exception_fault;
  fail(exception_fault);
  return c->failed;
}
uint64_t join(unsigned long hi, unsigned long lo) noexcept {
  return (uint64_t(hi) << 32) | uint64_t(lo);
}
// Fills both channels of buffer half `index` with silence, so that a half the
// render did not write never plays again what it held. Callers hold audio
// admission: the buffers stay alive.
void silence(Context *c, long index) noexcept {
  if (!c || index < 0 || index >= 2) return;
  for (unsigned i = 0; i < 2; ++i)
    if (void *b = c->buffers[i].buffers[index]) memset(b, c->silence, c->extent);
}
void audio(ASIOTime *time, long index) noexcept {
  Admission context(context_gate);
  if (!context.held) return;
  Admission admitted_audio(audio_gate);
  if (!admitted_audio.held) return;
  Context *c = current.load(std::memory_order_acquire);
  Execution execution;
  if (!execution.held) {
    // The SDK allows a nested call when the host falls behind: that block is
    // skipped, and plays silence unless it is the one being rendered.
    if (index != rendering.load(std::memory_order_acquire)) silence(c, index);
    return;
  }
  rendering.store(index, std::memory_order_release);
  bool rendered = false;
  try {
    if (c && index >= 0 && index < 2 && !fault.load(std::memory_order_acquire)) {
      player_asio_time t{};
      t.priming = starting.load(std::memory_order_acquire) ? 1 : 0;
      t.output_latency = latency.load(std::memory_order_acquire);
      t.resync = resync.exchange(false, std::memory_order_acq_rel) ? 1 : 0;
      if (time) {
        t.sample_position = join(time->timeInfo.samplePosition.hi, time->timeInfo.samplePosition.lo);
        t.system_ns = join(time->timeInfo.systemTime.hi, time->timeInfo.systemTime.lo);
        t.flags = time->timeInfo.flags;
      } else if (!t.priming) {
        ASIOSamples pos{}; ASIOTimeStamp stamp{};
        if (c->driver->getSamplePosition(&pos, &stamp) == ASE_OK) {
          t.sample_position = join(pos.hi, pos.lo);
          t.system_ns = join(stamp.hi, stamp.lo);
          t.flags = kSamplePositionValid | kSystemTimeValid;
        }
      }
      int32_t result = c->render(c->user, c->buffers[0].buffers[index], c->buffers[1].buffers[index], &t);
      rendered = !result;
      if (result) fail(result);
      // As the SDK's sample host, the result of outputReady after the probe is ignored.
      else if (c->ready) c->driver->outputReady();
    } else if (c && !fault.load(std::memory_order_acquire)) {
      // A fault already posted keeps its code.
      fail(-5);
    }
  } catch (...) {
    // An exception from the driver calls or the render. The guards are still
    // held while the fault is posted.
    rendered = false;
    fail(exception_fault);
  }
  if (!rendered) silence(c, index);
  rendering.store(-1, std::memory_order_release);
}
void buffer_switch(long index, ASIOBool) noexcept { audio(nullptr, index); }
ASIOTime *time_switch(ASIOTime *time, long index, ASIOBool) noexcept { audio(time, index); return nullptr; }
void rate_change(ASIOSampleRate) noexcept {
  Admission context(context_gate);
  if (!context.held) return;
  fail(-6);
}
long message(long selector, long value, void *, double *) noexcept {
  Admission context(context_gate);
  if (!context.held) return 0;
  long result = 0;
  if (selector == kAsioSelectorSupported) {
    result = value == kAsioEngineVersion || value == kAsioResetRequest || value == kAsioResyncRequest ||
             value == kAsioLatenciesChanged || value == kAsioSupportsTimeInfo;
  } else if (selector == kAsioEngineVersion) result = 2;
  else if (selector == kAsioSupportsTimeInfo) result = 1;
  else if (selector == kAsioResetRequest) {
    // Closed and reopened by the owner, never inside this callback.
    fail(-7); result = 1;
  } else if (selector == kAsioResyncRequest) {
    resync.store(true, std::memory_order_release); result = 1;
  } else if (selector == kAsioLatenciesChanged) {
    latencies_changed.store(true, std::memory_order_release);
    if (Context *c = current.load(std::memory_order_acquire)) SetEvent(c->wake);
    result = 1;
  }
  return result;
}
bool format(IASIO *d, bool dsd) {
  if (!dsd) {
    ASIOIoFormat current_format{}; current_format.FormatType = kASIOFormatInvalid;
    const ASIOError e = d->future(kAsioGetIoFormat, &current_format);
    // A PCM-only driver may not implement the IO format query: the SDK answers
    // an unknown selector with ASE_InvalidParameter, the IO format selectors
    // with ASE_NotPresent. Both mean PCM.
    if (e == ASE_NotPresent || e == ASE_InvalidParameter) return true;
    if (e != ASE_SUCCESS) return false;
    if (current_format.FormatType == kASIOPCMFormat) return true;
    if (current_format.FormatType != kASIODSDFormat) return false;
    // A driver in DSD mode must switch to PCM and read it back.
  }
  ASIOIoFormat f{}; f.FormatType = dsd ? kASIODSDFormat : kASIOPCMFormat;
  if (d->future(kAsioCanDoIoFormat, &f) != ASE_SUCCESS || f.FormatType != (dsd ? 1 : 0)) return false;
  if (d->future(kAsioSetIoFormat, &f) != ASE_SUCCESS || f.FormatType != (dsd ? 1 : 0)) return false;
  f.FormatType = kASIOFormatInvalid;
  return d->future(kAsioGetIoFormat, &f) == ASE_SUCCESS && f.FormatType == (dsd ? 1 : 0);
}
// The buffer size PortAudio picks for R2, which asks no frames per buffer: the
// smallest size getBufferSize allows at or above target, from min to max in steps
// of granularity or in powers of two when it is -1; preferred alone when
// granularity is 0; max when target is above it.
long buffer_size(long min, long max, long preferred, long granularity, unsigned long long target) {
  if (target <= (unsigned long long)min) return min;
  if (target >= (unsigned long long)max) return max;
  if (granularity == 0) return preferred;
  unsigned long long n;
  if (granularity == -1) {
    n = 1;
    while (n < target) n *= 2;
  } else {
    n = (target + granularity - 1) / granularity * granularity;
  }
  return n < (unsigned long long)min ? min : n > (unsigned long long)max ? max : long(n);
}
// Sample type of output channels 0 and 1 in the current IO format; -1 without
// two outputs, without the channel info or with two different types.
long output_type(IASIO *d) {
  long inputs = 0, outputs = 0;
  if (d->getChannels(&inputs, &outputs) != ASE_OK || outputs < 2) return -1;
  ASIOChannelInfo info[2]{};
  for (long i = 0; i < 2; ++i) {
    info[i].channel = i;
    info[i].isInput = ASIOFalse;
    if (d->getChannelInfo(&info[i]) != ASE_OK) return -1;
  }
  return info[0].type == info[1].type ? info[0].type : -1;
}
uint32_t rate_mask(IASIO *d, const uint32_t *rates, uint32_t count) {
  uint32_t mask = 0;
  for (uint32_t i = 0; i < count; ++i)
    if (d->canSampleRate(rates[i]) == ASE_OK) mask |= uint32_t(1) << i;
  return mask;
}
uint32_t width(long type, bool dsd) {
  if (dsd) return (type == ASIOSTDSDInt8LSB1 || type == ASIOSTDSDInt8MSB1) ? 1 : 0;
  switch (type) {
    case ASIOSTInt16LSB: case ASIOSTInt16MSB: return 2;
    case ASIOSTInt24LSB: case ASIOSTInt24MSB: return 3;
    case ASIOSTInt32LSB: case ASIOSTInt32MSB: case ASIOSTInt32LSB24: return 4;
    default: return 0;
  }
}
}
extern "C" void *player_asio_open(const uint16_t *id, void *window, void *wake, uint32_t rate,
 uint32_t dsd, uint32_t align, uint32_t latency_us, player_asio_render render, void *user,
 player_asio_opened *out, player_asio_open_report *report, int32_t *error) noexcept {
  *error = -1;
  *report = {};
  Context *c = nullptr;
  bool own_claim = false;
  try {
    bool expected = false;
    if (!claimed.compare_exchange_strong(expected, true)) return nullptr;
    own_claim = true;
    c = new (std::nothrow) Context;
    if (!c) { claimed.store(false); return nullptr; }
    c->wake = static_cast<HANDLE>(wake);
    current.store(c, std::memory_order_release);
    fault.store(0); resync.store(false); latencies_changed.store(false); context_gate.open();
    c->render = render; c->user = user;
    // report->step names the step that failed when the open stops there.
    report->step = 1;
    CLSID clsid{};
    HRESULT hr = CLSIDFromString(reinterpret_cast<LPCOLESTR>(id), &clsid);
    if (FAILED(hr)) return c;
    report->step = 2;
    hr = CoCreateInstance(clsid, nullptr, CLSCTX_INPROC_SERVER, clsid, reinterpret_cast<void **>(&c->driver));
    if (FAILED(hr) || !c->driver) return c;
    report->step = 3;
    if (!c->driver->init(window)) return c;
    // PortAudio's default high latency for R2: the largest buffer at the first
    // rate of its search order the driver can take, none when it takes none.
    double suggested = latency_us / 1e6;
    if (!latency_us) {
      long min = 0, max = 0, preferred = 0, granularity = 0;
      if (c->driver->getBufferSize(&min, &max, &preferred, &granularity) == ASE_OK) {
        for (double r : {44100.0, 48000.0, 32000.0, 24000.0, 22050.0, 88200.0, 96000.0,
                         192000.0, 16000.0, 12000.0, 11025.0, 9600.0, 8000.0}) {
          const ASIOError e = c->driver->canSampleRate(r);
          if (e != ASE_NoClock && e != ASE_NotPresent) {
            suggested = (max > preferred ? max : preferred) / r;
            break;
          }
        }
      }
    }
    // Select the mode and the exact rate before creating the buffers.
    report->step = 4;
    if (!format(c->driver, dsd != 0)) return c;
    report->step = 5;
    if (c->driver->canSampleRate(rate) != ASE_OK || c->driver->setSampleRate(rate) != ASE_OK) return c;
    report->step = 6;
    double actual = 0;
    if (c->driver->getSampleRate(&actual) != ASE_OK || actual != rate) return c;
    report->step = 7;
    const long type = output_type(c->driver);
    if (type < 0) return c;
    report->step = 8;
    uint32_t bytes = width(type, dsd != 0);
    if (!bytes) return c;
    report->step = 9;
    long min = 0, max = 0, preferred = 0, granularity = 0;
    if (c->driver->getBufferSize(&min, &max, &preferred, &granularity) != ASE_OK) return c;
    *report = {9, int32_t(min), int32_t(max), int32_t(preferred), int32_t(granularity), 0};
    report->step = 10;
    c->callbacks = {buffer_switch, rate_change, message, time_switch};
    for (long i = 0; i < 2; ++i) c->buffers[i].channelNum = i;
    // As PortAudio for R2: the size for the suggested latency, and the preferred
    // size when the driver refuses it. Even after a failed createBuffers the
    // context lives until the final Release, since the driver may still call back.
    const long chosen = buffer_size(min, max, preferred, granularity,
                                    (unsigned long long)(suggested * rate + 0.5));
    long size = 0;
    if (chosen > 0 && chosen % long(align) == 0 &&
        c->driver->createBuffers(c->buffers, 2, chosen, &c->callbacks) == ASE_OK)
      size = chosen;
    else if (chosen != preferred && preferred > 0 && preferred % long(align) == 0 &&
             c->driver->createBuffers(c->buffers, 2, preferred, &c->callbacks) == ASE_OK)
      size = preferred;
    if (!size) return c;
    report->chosen = int32_t(size);
    c->created = true;
    const uint32_t frames = uint32_t(size) / (dsd ? 8 : 1);
    for (unsigned i = 0; i < 2; ++i) {
      for (unsigned j = 0; j < 2; ++j) if (!c->buffers[i].buffers[j]) return c;
    }
    const size_t extent = size_t(frames) * bytes;
    c->extent = extent;
    c->silence = dsd ? 0x69 : 0;
    c->dsd = dsd != 0;
    for (unsigned j = 0; j < 2; ++j) {
      uintptr_t a = reinterpret_cast<uintptr_t>(c->buffers[0].buffers[j]);
      uintptr_t b = reinterpret_cast<uintptr_t>(c->buffers[1].buffers[j]);
      if (a > UINTPTR_MAX - extent || b > UINTPTR_MAX - extent || !(a + extent <= b || b + extent <= a)) return c;
    }
    c->ready = c->driver->outputReady() == ASE_OK;
    report->step = 11;
    long in_latency = 0, out_latency = 0;
    if (c->driver->getLatencies(&in_latency, &out_latency) != ASE_OK || out_latency < 0) return c;
    report->step = 12;
    latency.store(uint32_t(out_latency) / (dsd ? 8u : 1u), std::memory_order_release);
    *out = {int32_t(type), frames, uint32_t(size), bytes, latency.load(), uint32_t(c->ready)};
    // A fault posted during createBuffers fails the open.
    *error = fault.load() ? -1 : 0;
    return c;
  } catch (...) {
    *error = exception_fault;
    if (c) {
      // The driver may hold the callbacks even if it threw midway: keep the
      // context for close.
      poison(c);
      return c;
    }
    if (own_claim) claimed.store(false, std::memory_order_release);
    return nullptr;
  }
}
// Loads an instance of its own, with no buffers and no callbacks, so the open
// stream's context and gates stay untouched.
extern "C" int32_t player_asio_query(const uint16_t *id, void *window, const uint32_t *dsd_rates,
 uint32_t dsd_count, player_asio_query_result *out) noexcept {
  *out = {};
  out->dsd_type = -1;
  if (dsd_count > 32) return -1;
  IASIO *driver = nullptr;
  int32_t result = -1;
  try {
    CLSID clsid{};
    if (SUCCEEDED(CLSIDFromString(reinterpret_cast<LPCOLESTR>(id), &clsid)) &&
        SUCCEEDED(CoCreateInstance(clsid, nullptr, CLSCTX_INPROC_SERVER, clsid,
                                   reinterpret_cast<void **>(&driver))) &&
        driver && driver->init(window)) {
      // The SDK sizes the name at 32 characters; the larger buffer absorbs a
      // driver that writes more.
      char name[128]{};
      driver->getDriverName(name);
      name[127] = 0;
      MultiByteToWideChar(CP_ACP, 0, name, -1, reinterpret_cast<LPWSTR>(out->name), 128);
      out->name[127] = 0;
      // In DSD mode the sample rate is the DSD bit rate per channel.
      if (dsd_count && format(driver, true)) {
        out->dsd_type = output_type(driver);
        out->dsd_rates = rate_mask(driver, dsd_rates, dsd_count);
        // Back to PCM. The result is not checked: an open switches a driver
        // left in DSD itself.
        format(driver, false);
      }
      result = 0;
    }
  } catch (...) {
    result = exception_fault;
  }
  if (driver) {
    try {
      // IASIO has no exit method: the final Release unloads the driver.
      driver->Release();
    } catch (...) {
      result = exception_fault;
    }
  }
  return result;
}
extern "C" int32_t player_asio_start(void *handle) noexcept {
  Context *c = static_cast<Context *>(handle);
  if (!c || !c->created || c->started || fault.load()) return -1;
  try {
    // Prefill both buffer halves before the driver starts.
    player_asio_time t{}; t.priming = 1;
    for (unsigned i = 0; i < 2; ++i)
      if (c->render(c->user, c->buffers[0].buffers[i], c->buffers[1].buffers[i], &t)) return -1;
    c->started = true;
    Starting priming;
    audio_gate.open();
    ASIOError e = c->driver->start();
    return e == ASE_OK ? 0 : -1;
  } catch (...) {
    // started is already set, so close calls stop even if start threw midway.
    fail(exception_fault);
    return exception_fault;
  }
}
extern "C" int32_t player_asio_poll(void *handle, uint32_t *output_latency) noexcept {
  Context *c = static_cast<Context *>(handle);
  // The driver announced new latencies: read them on the owner thread, as the SDK asks.
  if (c && c->created && latencies_changed.exchange(false, std::memory_order_acq_rel)) {
    try {
      long in_latency = 0, out_latency = 0;
      if (c->driver->getLatencies(&in_latency, &out_latency) == ASE_OK && out_latency >= 0)
        latency.store(uint32_t(out_latency) / (c->dsd ? 8u : 1u), std::memory_order_release);
    } catch (...) {
      fail(exception_fault);
    }
  }
  *output_latency = latency.load(std::memory_order_acquire);
  return fault.load(std::memory_order_acquire);
}
extern "C" int32_t player_asio_close(void *handle) noexcept {
  Context *c = static_cast<Context *>(handle);
  if (!c) return 0;
  // Like the SDK's ASIOExit: stop, dispose the buffers, release the driver. A
  // failed step is reported and the driver is released anyway. Late callbacks
  // find the gates shut.
  if (c->stage == 0) {
    audio_gate.shut();
    if (c->started) {
      try {
        if (c->driver->stop() != ASE_OK && !c->failed) c->failed = -1;
      } catch (...) {
        c->failed = exception_fault;
      }
    }
    c->stage = 1;
  }
  if (!audio_gate.empty()) return 1;
  if (c->stage == 1) {
    if (c->created) {
      try {
        if (c->driver->disposeBuffers() != ASE_OK && !c->failed) c->failed = -1;
      } catch (...) {
        c->failed = exception_fault;
      }
    }
    c->stage = 2; context_gate.shut();
  }
  if (!context_gate.empty()) return 1;
  // IASIO has no exit method: the final Release unloads the driver.
  if (IASIO *driver = c->driver) {
    c->driver = nullptr; // cleared first: Release can destroy the driver, then throw
    try {
      // The returned reference count is ignored, as in the SDK's asioCloseDriver.
      driver->Release();
    } catch (...) {
      c->failed = exception_fault;
    }
  }
  const int32_t result = c->failed;
  current.store(nullptr, std::memory_order_release);
  delete c;
  claimed.store(false, std::memory_order_release);
  return result;
}
