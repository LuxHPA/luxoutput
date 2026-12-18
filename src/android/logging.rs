// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Logging of the library.
//!
//! Every `log` record up to the level installed with the event callback goes
//! to the platform log (logcat on Android, standard error elsewhere) and to
//! the log events of the library. Any
//! thread can log, audio threads included: a record is formatted into a
//! preallocated slot of a lock-free queue, with no allocation and no lock,
//! and a writer thread drains the queue. When the queue is full the record
//! is dropped and counted, and the writer reports the count.
#![allow(unsafe_code)]

use std::cell::UnsafeCell;
use std::ffi::CStr;
use std::fmt::{self, Write as _};
use std::sync::Once;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use log::{Level, LevelFilter, Log, Metadata, Record};

use crate::events;

/// Tag of the library records in logcat.
const TAG: &CStr = c"LuxDroid";

const SLOTS: usize = 4096;
const TEXT_BYTES: usize = 500;
const TRUNCATED: &str = " [truncated]";
const WRITER_PERIOD: Duration = Duration::from_millis(20);

static QUEUE: Queue = Queue::new();
static INIT: Once = Once::new();

/// Installs the library logger, which also reports panics, and starts its
/// writer thread. Calls after the first one have no effect.
pub fn init() {
    INIT.call_once(|| {
        if log::set_logger(&Logger).is_ok() {
            log::set_max_level(LevelFilter::Trace);
        }
        // Panics reach the log, which Android keeps, besides standard error,
        // which it drops.
        let report = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            log::error!("panic: {info}");
            report(info);
        }));
        if let Err(error) = thread::Builder::new()
            .name("luxdroid-log".to_owned())
            .spawn(writer)
        {
            sink::platform(Level::Error, &format!("log writer not started: {error}"));
        }
    });
}

struct Logger;

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        events::within(level(metadata.level()))
    }

    fn log(&self, record: &Record) {
        // Debug and trace records of the dependencies are not about audio.
        if self.enabled(record.metadata())
            && (record.target().starts_with("luxoutput") || record.level() <= Level::Info)
        {
            QUEUE.push(record);
        }
    }

    fn flush(&self) {}
}

/// One record in the queue.
struct Entry {
    level: Level,
    /// The module and the line that logged the record.
    function: &'static str,
    line: u32,
    length: usize,
    text: [u8; TEXT_BYTES],
}

impl Entry {
    const EMPTY: Self = Self {
        level: Level::Info,
        function: "",
        line: 0,
        length: 0,
        text: [0; TEXT_BYTES],
    };

    fn text(&self) -> &str {
        // The writer only stores whole UTF-8 characters.
        std::str::from_utf8(&self.text[..self.length]).unwrap_or("")
    }
}

/// Formats into the fixed text of an entry, cutting at a character boundary
/// and marking the cut.
struct EntryWriter<'a> {
    entry: &'a mut Entry,
    full: bool,
}

impl fmt::Write for EntryWriter<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if self.full {
            return Ok(());
        }
        let room = TEXT_BYTES - TRUNCATED.len() - self.entry.length;
        let mut take = text.len().min(room);
        while !text.is_char_boundary(take) {
            take -= 1;
        }
        let start = self.entry.length;
        self.entry.text[start..start + take].copy_from_slice(&text.as_bytes()[..take]);
        self.entry.length += take;
        if take < text.len() {
            let start = self.entry.length;
            self.entry.text[start..start + TRUNCATED.len()].copy_from_slice(TRUNCATED.as_bytes());
            self.entry.length += TRUNCATED.len();
            self.full = true;
        }
        Ok(())
    }
}

struct Slot {
    /// Vyukov sequence number of the slot, stored minus the slot index so
    /// that every slot starts at zero in a constant initializer.
    sequence: AtomicUsize,
    entry: UnsafeCell<Entry>,
}

/// Bounded multi-producer queue (Dmitry Vyukov's algorithm) with a single
/// consumer, the writer thread.
struct Queue {
    slots: [Slot; SLOTS],
    head: AtomicUsize,
    tail: AtomicUsize,
    dropped: AtomicU64,
}

// SAFETY: a slot's entry is written only by the producer that won the slot
// through `head`, and read only by the consumer after the producer
// published it through the slot sequence, so no entry is accessed by two
// threads at once.
unsafe impl Sync for Queue {}

impl Queue {
    const fn new() -> Self {
        Self {
            slots: [const {
                Slot {
                    sequence: AtomicUsize::new(0),
                    entry: UnsafeCell::new(Entry::EMPTY),
                }
            }; SLOTS],
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    fn sequence(&self, index: usize) -> usize {
        self.slots[index]
            .sequence
            .load(Ordering::Acquire)
            .wrapping_add(index)
    }

    fn publish(&self, index: usize, sequence: usize) {
        self.slots[index]
            .sequence
            .store(sequence.wrapping_sub(index), Ordering::Release);
    }

    fn push(&self, record: &Record) {
        let mut position = self.head.load(Ordering::Relaxed);
        loop {
            let index = position % SLOTS;
            let lag = self.sequence(index).wrapping_sub(position) as isize;
            if lag == 0 {
                match self.head.compare_exchange_weak(
                    position,
                    position.wrapping_add(1),
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(current) => position = current,
                }
            } else if lag < 0 {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                return;
            } else {
                position = self.head.load(Ordering::Relaxed);
            }
        }
        let index = position % SLOTS;
        // SAFETY: this producer won the slot; see `unsafe impl Sync`.
        let entry = unsafe { &mut *self.slots[index].entry.get() };
        entry.level = record.level();
        entry.function = record.module_path_static().unwrap_or("");
        entry.line = record.line().unwrap_or(0);
        entry.length = 0;
        let mut writer = EntryWriter { entry, full: false };
        let _ = write!(writer, "{}: {}", record.target(), record.args());
        self.publish(index, position.wrapping_add(1));
    }

    /// Hands the oldest entry to `consume`, if there is one.
    fn pop(&self, consume: impl FnOnce(&Entry)) -> bool {
        let position = self.tail.load(Ordering::Relaxed);
        let index = position % SLOTS;
        if self.sequence(index) != position.wrapping_add(1) {
            return false;
        }
        // SAFETY: the producer published the slot; see `unsafe impl Sync`.
        consume(unsafe { &*self.slots[index].entry.get() });
        self.publish(index, position.wrapping_add(SLOTS));
        self.tail.store(position.wrapping_add(1), Ordering::Relaxed);
        true
    }
}

/// The level of the log events for a `log` level.
fn level(level: Level) -> events::Level {
    match level {
        Level::Error => events::Level::Error,
        Level::Warn => events::Level::Warn,
        Level::Info => events::Level::Info,
        Level::Debug | Level::Trace => events::Level::Debug,
    }
}

fn writer() {
    loop {
        let mut handled = 0;
        while QUEUE.pop(|entry| {
            sink::platform(entry.level, entry.text());
            let level = level(entry.level);
            if events::enabled(level) {
                events::emit_waiting(
                    level,
                    entry.function,
                    entry.line,
                    format_args!("{}", entry.text()),
                );
            }
        }) {
            handled += 1;
        }
        let dropped = QUEUE.dropped.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            let text =
                format!("luxoutput::android::logging: {dropped} log records dropped, queue full");
            sink::platform(Level::Warn, &text);
            if events::enabled(events::Level::Warn) {
                events::emit_waiting(
                    events::Level::Warn,
                    module_path!(),
                    line!(),
                    format_args!("{text}"),
                );
            }
        }
        if handled == 0 {
            thread::sleep(WRITER_PERIOD);
        }
    }
}

mod sink {
    use log::Level;

    #[cfg(target_os = "android")]
    pub(crate) fn platform(level: Level, text: &str) {
        use std::ffi::{c_char, c_int};

        #[link(name = "log")]
        unsafe extern "C" {
            fn __android_log_write(
                priority: c_int,
                tag: *const c_char,
                text: *const c_char,
            ) -> c_int;
        }

        let priority = match level {
            Level::Error => 6,
            Level::Warn => 5,
            Level::Info => 4,
            Level::Debug => 3,
            Level::Trace => 2,
        };
        let mut buffer = [0u8; super::TEXT_BYTES + 1];
        let length = text.len().min(super::TEXT_BYTES);
        buffer[..length].copy_from_slice(&text.as_bytes()[..length]);
        for byte in &mut buffer[..length] {
            if *byte == 0 {
                *byte = b' ';
            }
        }
        // SAFETY: both strings are NUL-terminated and outlive the call.
        unsafe {
            __android_log_write(
                priority,
                super::TAG.as_ptr(),
                buffer.as_ptr().cast::<c_char>(),
            );
        }
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn platform(level: Level, text: &str) {
        eprintln!("{} {level} {text}", super::TAG.to_string_lossy());
    }
}
