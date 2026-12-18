// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the library tells the application from its service thread: an output lost, a volume
//! set on a control outside the player, and its log lines. The service thread, which also
//! follows the hardware volume controls, hands them to the callback the application installs:
//! its own events directly, those of the other threads through a queue of 256. A log line
//! that finds the queue full is dropped and counted, so that no audio thread waits for the log,
//! and the service thread reports the count; the other events, and the lines of the Android
//! log writer, wait for room.
use crate::format::Followed;
use std::{
    cell::Cell,
    ffi::c_void,
    fmt,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    },
    time::{Duration, Instant, SystemTime},
};

/// Log levels, from the least verbose.
#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
}
impl Level {
    /// The level of `lux_log_level` code `code`; above the most verbose it is the most verbose.
    pub fn from_code(code: u32) -> Self {
        match code {
            0 => Self::Error,
            1 => Self::Warn,
            2 => Self::Info,
            _ => Self::Debug,
        }
    }
}

/// One log line: capture time, level, origin and the message, truncated at a character
/// boundary.
pub struct Record {
    pub time: SystemTime,
    pub level: Level,
    pub function: &'static str,
    pub line: u32,
    bytes: [u8; 2048],
    len: usize,
}
impl Record {
    /// An empty record captured now. Text written past 2048 bytes is dropped at a character
    /// boundary.
    pub fn new(level: Level, function: &'static str, line: u32) -> Self {
        Self {
            time: SystemTime::now(),
            level,
            function,
            line,
            bytes: [0; 2048],
            len: 0,
        }
    }
    /// The text written so far.
    pub fn message(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }
}
impl fmt::Write for Record {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let room = self.bytes.len() - self.len;
        let mut n = s.len().min(room);
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// What the service thread hands to the application. A log line travels inline, so that
/// logging does not allocate.
#[allow(clippy::large_enum_variant)]
pub enum Event {
    /// The output stopped on a failure; `status` is its `lux_status` code and `message` why.
    Lost {
        output: u64,
        status: i32,
        message: String,
    },
    /// A control took a level outside the player.
    Volume {
        followed: Followed,
    },
    Log(Record),
}

/// The application callback and its context.
#[derive(Clone, Copy)]
pub struct Callback {
    pub function: unsafe extern "C" fn(*mut c_void, *const crate::abi::lux_event),
    pub context: *mut c_void,
}
// SAFETY: the application declares the callback and its context callable from the service
// thread of the library; the library only passes the context back to the callback.
#[allow(unsafe_code)]
unsafe impl Send for Callback {}

static LEVEL: AtomicU8 = AtomicU8::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);
static CALLBACK: Mutex<Option<Callback>> = Mutex::new(None);
/// The queue of the service thread, created with the thread.
static QUEUE: OnceLock<SyncSender<Event>> = OnceLock::new();
/// The log lines dropped on a full queue since the service thread last reported them.
static DROPPED: AtomicU64 = AtomicU64::new(0);
/// The hardware volume controls the service thread follows.
pub type Follower = Box<dyn FnMut() -> Option<Followed> + Send>;
static FOLLOWERS: Mutex<Vec<(usize, Follower)>> = Mutex::new(Vec::new());
thread_local! {
    /// Set on the service thread.
    // The expansion of `thread_local!` for Android hides the const initializer from clippy
    #[cfg_attr(target_os = "android", allow(clippy::missing_const_for_thread_local))]
    static SERVICE_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// Whether lines of `level` pass the level installed with the callback: one relaxed load.
pub fn enabled(level: Level) -> bool {
    INSTALLED.load(Ordering::Relaxed) && level as u8 <= LEVEL.load(Ordering::Relaxed)
}

/// Whether lines of `level` pass the level installed, with a callback or without: one relaxed
/// load.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
pub fn within(level: Level) -> bool {
    level as u8 <= LEVEL.load(Ordering::Relaxed)
}

/// Makes `callback` the destination of every event, or none, with lines up to `level`.
pub fn install(callback: Option<Callback>, level: Level) {
    start();
    LEVEL.store(level as u8, Ordering::Relaxed);
    INSTALLED.store(callback.is_some(), Ordering::Relaxed);
    *CALLBACK.lock().unwrap_or_else(|e| e.into_inner()) = callback;
}

/// Queues `event` for the service thread: a log line that finds the queue full is dropped and
/// counted, any other event waits for room. The service thread delivers its own events at
/// once. Without a callback the event is discarded.
pub fn send(event: Event) {
    queue(event, false);
}

/// Queues `event` as [`send`] does, but a log line waits for room too: the Android log writer,
/// which is no audio thread, hands its lines on without losing them.
#[cfg(any(
    target_os = "android",
    all(test, any(target_os = "linux", target_os = "macos"))
))]
pub fn emit_waiting(level: Level, function: &'static str, line: u32, args: fmt::Arguments<'_>) {
    let mut record = Record::new(level, function, line);
    let _ = fmt::write(&mut record, args);
    queue(Event::Log(record), true);
}

/// Delivers `event` on the service thread, or queues it, a log line without waiting unless
/// `wait`.
fn queue(event: Event, wait: bool) {
    if !INSTALLED.load(Ordering::Acquire) {
        return;
    }
    if SERVICE_THREAD.get() {
        deliver(&event);
        return;
    }
    let queue = start();
    match event {
        Event::Log(_) if !wait => {
            if let Err(TrySendError::Full(_)) = queue.try_send(event) {
                DROPPED.fetch_add(1, Ordering::Relaxed);
            }
        }
        _ => {
            let _ = queue.send(event);
        }
    }
}

/// Called by the macros once the level is known to be enabled.
pub fn emit(level: Level, function: &'static str, line: u32, args: fmt::Arguments<'_>) {
    let mut record = Record::new(level, function, line);
    let _ = fmt::write(&mut record, args);
    send(Event::Log(record));
}

/// Has the service thread follow a control with `follow` under `key`, replacing the one
/// followed under the same key.
pub fn follow(key: usize, follow: Follower) {
    start();
    let mut followers = FOLLOWERS.lock().unwrap_or_else(|e| e.into_inner());
    followers.retain(|(k, _)| *k != key);
    followers.push((key, follow));
}

/// Starts the service thread once; the queue of the thread.
fn start() -> &'static SyncSender<Event> {
    QUEUE.get_or_init(|| {
        let (queue, events) = mpsc::sync_channel(256);
        // The thread lives as long as the process: the queue sender stays in QUEUE.
        let _ = std::thread::Builder::new()
            .name("luxoutput-service".into())
            .spawn(move || serve(events));
        queue
    })
}

/// Hands the queued events to the callback, and every 10 ms reads the controls followed and
/// reports the log lines dropped.
fn serve(events: Receiver<Event>) {
    const PERIOD: Duration = Duration::from_millis(10);
    SERVICE_THREAD.set(true);
    let mut next = Instant::now() + PERIOD;
    loop {
        match events.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(event) => deliver(&event),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if Instant::now() >= next {
            next = Instant::now() + PERIOD;
            let dropped = DROPPED.swap(0, Ordering::Relaxed);
            if dropped > 0 {
                let mut record = Record::new(Level::Warn, "luxoutput::events::serve", line!());
                let _ = fmt::write(&mut record, format_args!("{dropped} log lines dropped"));
                deliver(&Event::Log(record));
            }
            // The followers run outside the lock: one may register a follower again.
            let mut current =
                std::mem::take(&mut *FOLLOWERS.lock().unwrap_or_else(|e| e.into_inner()));
            let changes: Vec<Followed> = current
                .iter_mut()
                .filter_map(|(_, follow)| follow())
                .collect();
            let mut followers = FOLLOWERS.lock().unwrap_or_else(|e| e.into_inner());
            current.retain(|(key, _)| followers.iter().all(|(k, _)| k != key));
            followers.splice(0..0, current);
            drop(followers);
            for followed in changes {
                deliver(&Event::Volume { followed });
            }
        }
    }
}

/// Calls the callback with `event`, when one is installed.
fn deliver(event: &Event) {
    let callback = *CALLBACK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(callback) = callback {
        crate::abi::deliver(callback, event);
    }
}

/// The path of the enclosing function, like C's `__FUNCTION__`.
macro_rules! function {
    () => {{
        fn f() {}
        ::core::any::type_name_of_val(&f)
    }};
}
macro_rules! log_at {
    ($level:ident, $($arg:tt)+) => {
        if $crate::events::enabled($crate::events::Level::$level) {
            $crate::events::emit(
                $crate::events::Level::$level,
                $crate::events::function!(),
                line!(),
                format_args!($($arg)+),
            );
        }
    };
}
#[cfg(not(target_os = "android"))]
macro_rules! log_error {
    ($($arg:tt)+) => {
        $crate::events::log_at!(Error, $($arg)+)
    };
}
#[cfg(not(target_os = "android"))]
#[allow(unused_macros)]
macro_rules! log_warn {
    ($($arg:tt)+) => {
        $crate::events::log_at!(Warn, $($arg)+)
    };
}
macro_rules! log_info {
    ($($arg:tt)+) => {
        $crate::events::log_at!(Info, $($arg)+)
    };
}
#[allow(unused_macros)]
macro_rules! log_debug {
    ($($arg:tt)+) => {
        $crate::events::log_at!(Debug, $($arg)+)
    };
}
#[allow(unused_imports)]
pub(crate) use {function, log_at, log_debug, log_info};
#[cfg(not(target_os = "android"))]
#[allow(unused_imports)]
pub(crate) use {log_error, log_warn};

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::*;
    use std::ffi::CStr;
    use std::sync::{Condvar, atomic::AtomicUsize};

    static HELD: (Mutex<bool>, Condvar) = (Mutex::new(true), Condvar::new());
    static SEEN: AtomicUsize = AtomicUsize::new(0);
    static REPORTED: AtomicBool = AtomicBool::new(false);

    /// Holds the service thread on the first line until the test lets it go, then notes the
    /// report of the lines dropped.
    unsafe extern "C" fn held(_: *mut c_void, event: *const crate::abi::lux_event) {
        // SAFETY: the library passes a valid event whose message lives for the call.
        let message = unsafe { (*event).message };
        if !message.is_null()
            && unsafe { CStr::from_ptr(message) }
                .to_string_lossy()
                .ends_with("log lines dropped")
        {
            REPORTED.store(true, Ordering::SeqCst);
        }
        SEEN.fetch_add(1, Ordering::SeqCst);
        let (lock, released) = &HELD;
        let mut held = lock.lock().unwrap();
        while *held {
            held = released.wait(held).unwrap();
        }
    }

    #[test]
    fn a_full_queue_drops_and_counts_log_lines_without_waiting() {
        install(
            Some(Callback {
                function: held,
                context: std::ptr::null_mut(),
            }),
            Level::Debug,
        );
        let started = Instant::now();
        for n in 0..1000 {
            emit(Level::Debug, "test", line!(), format_args!("line {n}"));
        }
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(SEEN.load(Ordering::SeqCst) <= 1);
        *HELD.0.lock().unwrap() = false;
        HELD.1.notify_all();
        let waited = Instant::now();
        while !REPORTED.load(Ordering::SeqCst) && waited.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        install(None, Level::Error);
        assert!(REPORTED.load(Ordering::SeqCst));
    }
}
