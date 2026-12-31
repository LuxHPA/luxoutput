// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The isochronous streaming engine: a queue of OUT URBs whose packet sizes
//! follow the rate the DAC reports, refilled from a [`Source`] on a thread
//! of its own. The same thread polls the interrupt endpoint of the
//! AudioControl interface, since usbfs hands every completed URB of the
//! device to whoever reaps, and wakes the notifier with what it reports.
//!
//! Everything the thread touches is allocated before it starts: URBs,
//! buffers and statistics. The loop takes no locks and allocates nothing;
//! it blocks only in the kernel, waiting for the next URB to complete.

use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use log::{debug, info, warn};
use luxoutput_pack::WireFormat;

use crate::caps::{Format, packet_interval, packets_per_second};
use crate::control::{Controls, UAC2_EP_DATA_OVERRUN, UAC2_EP_DATA_UNDERRUN};
use crate::error::{Error, Result};
use crate::feedback::{Feedback, PacketSizer, q16_to_hz};
use crate::notify::{Notifier, Waker};
use crate::quirks::FeedbackFix;
use crate::usbfs::{
    IsoPacket, IsoUrb, MAX_ISO_PACKETS, URB_ISO_ASAP, URB_TYPE_INTERRUPT, URB_TYPE_ISO, UrbHeader,
    UsbFs,
};

/// How much a [`Source::fill`] call produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    /// Bytes written; fewer than asked is an underrun, padded with silence.
    Data(usize),
    /// Bytes written, and the source has nothing more.
    End(usize),
}

/// Where the audio comes from. It runs on the streaming thread, so it must
/// not block, lock or allocate.
pub trait Source: Send {
    /// Fills `out` with whole frames in the wire format of the stream.
    fn fill(&mut self, out: &mut [u8]) -> Fill;

    /// Sees the audio of each URB right before it is submitted, without
    /// the silence that pads it. In DoP the markers are those of the wire:
    /// the stream keeps them alternating across the silence it pads.
    fn submitted(&mut self, _data: &[u8]) {}
}

/// Audio queued in the kernel ahead of the DAC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Buffer {
    Duration(Duration),
    /// Frames at the clock rate of the stream.
    Frames(u32),
}

impl Buffer {
    /// The audio the buffer holds at `rate` frames per second.
    pub fn duration(self, rate: u32) -> Duration {
        match self {
            Buffer::Duration(duration) => duration,
            Buffer::Frames(frames) => {
                Duration::from_secs_f64(f64::from(frames) / f64::from(rate.max(1)))
            }
        }
    }
}

/// How the queue is cut into URBs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Packets {
    /// URBs of up to 32 KiB at the largest packets, from 4 ms to 16 ms
    /// long.
    #[default]
    Default,
    /// Fewer URBs with more packets each: up to 115 packets and 32 KiB in
    /// each, at most 32 URBs at an interval of one bus interval and 400 at
    /// longer ones. A queue they cannot hold is cut as by default.
    Large,
    /// One packet in each URB, at most 800 URBs.
    One,
    /// Two packets in each URB, at most 800 URBs.
    Two,
}

/// Runs the loop of a stream. The loop must run on a thread that does
/// nothing else until it returns; [`ThreadRunner`] starts one of its own.
pub trait Runner: Send + Sync {
    /// Starts `work` and returns what keeps it running; the stream drops it
    /// once `work` has returned.
    fn run(&self, work: Box<dyn FnOnce() + Send>) -> std::io::Result<Box<dyn Send>>;
}

/// Runs the loop of a stream on a thread of its own.
pub struct ThreadRunner;

impl Runner for ThreadRunner {
    fn run(&self, work: Box<dyn FnOnce() + Send>) -> std::io::Result<Box<dyn Send>> {
        let thread = std::thread::Builder::new()
            .name("luxdroid-uac".into())
            .spawn(work)?;
        Ok(Box::new(thread))
    }
}

/// How a stream queues its audio and where its loop runs; by default 64 ms
/// queued in the URBs of [`Packets::Default`], on a thread of its own.
#[derive(Clone)]
pub struct StreamConfig {
    pub buffer: Buffer,
    pub packets: Packets,
    /// Silence the stream plays before the audio, while the DAC locks on it.
    pub warm_up: Duration,
    pub runner: Arc<dyn Runner>,
}

impl Default for StreamConfig {
    fn default() -> Self {
        StreamConfig {
            buffer: Buffer::Duration(Duration::from_millis(64)),
            packets: Packets::Default,
            warm_up: Duration::ZERO,
            runner: Arc::new(ThreadRunner),
        }
    }
}

impl std::fmt::Debug for StreamConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamConfig")
            .field("buffer", &self.buffer)
            .field("packets", &self.packets)
            .field("warm_up", &self.warm_up)
            .finish_non_exhaustive()
    }
}

/// Live counters of a stream, shared with the streaming thread.
#[derive(Debug, Default)]
pub(crate) struct Stats {
    /// Frames of audio submitted, silence excluded.
    pub frames: AtomicU64,
    /// Bytes of audio submitted, silence excluded.
    pub bytes: AtomicU64,
    pub urbs: AtomicU64,
    /// OUT packets the host controller completed with an error.
    pub packet_errors: AtomicU64,
    /// OUT packets completed without an error and sent shorter than queued.
    pub short_packets: AtomicU64,
    /// Times an OUT URB was submitted after the audio queued before it had
    /// already played out: the DAC ran dry.
    pub starved: AtomicU64,
    /// Least audio queued ahead of the DAC at a submission, in microseconds.
    pub min_headroom_us: AtomicI64,
    /// Frames of silence the source failed to fill.
    pub underrun_frames: AtomicU64,
    /// Packets limited to the maximum packet size of the endpoint.
    pub clamped: AtomicU64,
    /// Interrupt transfers that failed, and interrupt messages that asked for nothing to read.
    pub interrupt_errors: AtomicU64,
    pub interrupts_ignored: AtomicU64,
    pub feedback_min: AtomicU64,
    pub feedback_max: AtomicU64,
    pub feedback_accepted: AtomicU64,
    pub feedback_rejected: AtomicU64,
    /// Accepted values after the settling of the feedback, which the statistics cover.
    pub feedback_measured: AtomicU64,
    pub feedback_sum: AtomicU64,
    pub feedback_shift: AtomicI64,
}

/// What the device confirmed when the stream started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirmation {
    pub format: Format,
    pub wire: WireFormat,
    pub channels: u8,
    pub interface: u8,
    pub alt_setting: u8,
    /// Clock rate requested and the one the device read back.
    pub clock_rate: u32,
    pub clock_rate_read: u32,
    /// The device read the rate back. A USB Audio 1.0 endpoint without a
    /// sampling frequency control plays the single rate of its descriptor
    /// and cannot report it.
    pub clock_read_back: bool,
    /// The clock reported itself valid, when it has the control.
    pub clock_valid: Option<bool>,
    /// The alternate setting the device reports active, when it has the
    /// control.
    pub active_alt_setting: Option<u8>,
    pub high_speed: bool,
    pub feedback: FeedbackMode,
    /// Audio in each OUT URB, at the nominal rate, and at most in the queue
    /// of OUT URBs ahead of the DAC: with implicit feedback an OUT URB goes
    /// out for each capture URB that comes back, and the queue holds less.
    pub urb_duration: Duration,
    pub queue: Duration,
}

/// How the stream learns the rate of the DAC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedbackMode {
    /// A feedback endpoint.
    Explicit { endpoint: u8 },
    /// The packet sizes of a capture endpoint that runs on the same clock.
    Implicit { endpoint: u8 },
    /// The host clock: synchronous or adaptive sinks.
    None,
}

/// Summary of a stream.
#[derive(Clone, Debug)]
pub struct Report {
    pub confirmation: Confirmation,
    pub elapsed: Duration,
    pub frames: u64,
    pub bytes: u64,
    pub urbs: u64,
    pub packet_errors: u64,
    pub short_packets: u64,
    pub starved: u64,
    /// Least audio queued ahead of the DAC at a submission.
    pub min_headroom_ms: f64,
    pub underrun_frames: u64,
    pub clamped: u64,
    pub interrupt_errors: u64,
    pub interrupts_ignored: u64,
    pub feedback_accepted: u64,
    pub feedback_rejected: u64,
    pub feedback_shift: Option<i32>,
    /// Mean, lowest and highest rate the DAC reported once its feedback
    /// settled, in Hz.
    pub feedback_mean_hz: Option<f64>,
    pub feedback_min_hz: Option<f64>,
    pub feedback_max_hz: Option<f64>,
    /// The endpoint reports a data overrun or underrun at the end, when it
    /// has the USB Audio 2.0 control.
    pub data_overrun: Option<bool>,
    pub data_underrun: Option<bool>,
}

impl Report {
    /// Offset of the mean reported rate from the nominal clock rate, in
    /// parts per million.
    pub fn feedback_ppm(&self) -> Option<f64> {
        let nominal = self.confirmation.clock_rate as f64;
        self.feedback_mean_hz
            .map(|mean| (mean - nominal) / nominal * 1e6)
    }

    /// The stream reached the DAC without a gap or an error.
    pub fn clean(&self) -> bool {
        self.packet_errors == 0
            && self.short_packets == 0
            && self.starved == 0
            && self.underrun_frames == 0
            && self.clamped == 0
    }
}

/// Endpoint layout of a stream, resolved by the device.
#[derive(Clone, Debug)]
pub(crate) struct Plan {
    pub interface: u8,
    pub endpoint: u8,
    pub frame_bytes: usize,
    pub channels: usize,
    pub wire: WireFormat,
    pub high_speed: bool,
    /// Packets every 2^shift bus intervals.
    pub interval_shift: u32,
    pub max_frames: u32,
    /// Every packet carries `max_frames`, whatever the rate (`MaxPacketsOnly`).
    pub fill_max: bool,
    /// OUT URBs in the queue, and packets in each.
    pub urbs: usize,
    pub urb_packets: usize,
    /// The clock rate in Hz.
    pub rate: u32,
    /// The nominal rate and the highest the feedback may ask, Q16.16 frames
    /// per bus interval.
    pub nominal: u32,
    pub freq_max: u32,
    /// Every packet starts with the length of its data in 4 bytes, little
    /// endian.
    pub length_prefix: bool,
    /// How long the DAC takes to lock on the stream: no starved submission
    /// or underrun counts before.
    pub lock_delay: Duration,
    /// Frames of silence played before the audio.
    pub warm_up_frames: u64,
    pub feedback: Option<FeedbackPlan>,
    pub implicit: Option<ImplicitPlan>,
    pub interrupt: Option<InterruptPlan>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FeedbackPlan {
    pub endpoint: u8,
    pub packet_bytes: usize,
    pub interval_shift: u32,
    /// Packets in each feedback URB.
    pub urb_packets: usize,
    pub fix: FeedbackFix,
    /// Packets to ignore at the start.
    pub skipped: u32,
}

/// The interrupt endpoint of the AudioControl interface.
#[derive(Clone, Copy, Debug)]
pub(crate) struct InterruptPlan {
    pub endpoint: u8,
    pub packet_bytes: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ImplicitPlan {
    pub interface: u8,
    pub endpoint: u8,
    pub packet_bytes: usize,
    pub frame_bytes: usize,
    pub interval_shift: u32,
    /// Packets in each capture URB.
    pub urb_packets: usize,
    /// Capture URBs to ignore at the start.
    pub skipped: u32,
    /// A capture URB without data still sends an OUT URB.
    pub silence_on_empty: bool,
}

/// The frames that the packets of a capture URB tell for the packets of an
/// OUT URB, as Linux takes them (`snd_usb_packet_info`); none for a packet
/// that failed or carried nothing, which goes out at the rate in use.
#[derive(Clone, Copy)]
struct PacketInfo {
    packets: usize,
    frames: [u32; MAX_ISO_PACKETS],
}

/// The outcome of the loop of a stream, once it has returned.
#[derive(Default)]
struct Done {
    outcome: Mutex<Option<Result<()>>>,
    returned: Condvar,
}

/// A running stream.
pub struct Stream {
    usb: Arc<UsbFs>,
    interfaces: Vec<u8>,
    ending: Ending,
    stop: Arc<AtomicBool>,
    stats: Arc<Stats>,
    done: Arc<Done>,
    /// What keeps the loop running, until it has returned.
    running: Option<Box<dyn Send>>,
    notifier: Option<Notifier>,
    started: Instant,
    confirmation: Confirmation,
}

/// What the end of a stream reads of its endpoint: the USB Audio 2.0 Data
/// Overrun and Data Underrun controls, when readable.
pub(crate) struct Ending {
    pub controls: Controls,
    pub endpoint: u8,
    pub overrun: bool,
    pub underrun: bool,
}

impl Stream {
    pub(crate) fn start(
        usb: Arc<UsbFs>,
        plan: Plan,
        confirmation: Confirmation,
        source: Box<dyn Source>,
        notifier: Option<(Notifier, Waker)>,
        ending: Ending,
        runner: &dyn Runner,
    ) -> Result<Stream> {
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Stats::default());
        let interfaces: Vec<u8> = std::iter::once(plan.interface)
            .chain(plan.implicit.map(|implicit| implicit.interface))
            .collect();
        let (notifier, waker) = notifier.unzip();
        let mut engine = Engine::new(
            usb.clone(),
            plan,
            source,
            waker,
            stop.clone(),
            stats.clone(),
        );
        let done = Arc::new(Done::default());
        let finished = done.clone();
        let work = Box::new(move || {
            let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| engine.run()))
                .unwrap_or_else(|_| {
                    // The kernel writes to the URBs in flight: they come back before their
                    // buffers are freed.
                    engine.cancel_all();
                    Err(Error::Unsupported("the streaming thread panicked".into()))
                });
            *finished.outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
            finished.returned.notify_all();
        });
        let running = match runner.run(work) {
            Ok(running) => running,
            Err(error) => {
                if let Some(notifier) = notifier {
                    notifier.stop();
                }
                return Err(Error::io("start the streaming thread", error));
            }
        };
        Ok(Stream {
            usb,
            interfaces,
            ending,
            stop,
            stats,
            done,
            running: Some(running),
            notifier,
            started: Instant::now(),
            confirmation,
        })
    }

    /// What the device confirmed at the start.
    pub fn confirmation(&self) -> &Confirmation {
        &self.confirmation
    }

    /// The stream has ended: the source ran out, the device was lost or an
    /// error stopped it.
    pub fn is_finished(&self) -> bool {
        self.running.is_none()
            || self
                .done
                .outcome
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
    }

    /// Waits for the source to run out and the last audio to play.
    pub fn wait(mut self) -> Result<Report> {
        self.finish()
    }

    /// Stops at once, dropping what is queued.
    pub fn stop(mut self) -> Result<Report> {
        self.stop.store(true, Ordering::Release);
        self.finish()
    }

    fn finish(&mut self) -> Result<Report> {
        let outcome = match self.running.take() {
            Some(running) => {
                let mut outcome = self.done.outcome.lock().unwrap_or_else(|e| e.into_inner());
                while outcome.is_none() {
                    outcome = self
                        .done
                        .returned
                        .wait(outcome)
                        .unwrap_or_else(|e| e.into_inner());
                }
                let outcome = outcome.take().unwrap_or(Ok(()));
                drop(running);
                outcome
            }
            None => Ok(()),
        };
        if let Some(notifier) = self.notifier.take() {
            notifier.stop();
        }
        let mut report = self.report();
        if !matches!(outcome, Err(Error::DeviceLost)) {
            let ending = &self.ending;
            let condition = |readable: bool, selector: u8| {
                readable
                    .then(|| {
                        ending
                            .controls
                            .endpoint_condition(ending.endpoint, selector)
                    })
                    .and_then(|read| {
                        read.map_err(|error| debug!("endpoint condition unreadable: {error}"))
                            .ok()
                    })
            };
            report.data_overrun = condition(ending.overrun, UAC2_EP_DATA_OVERRUN);
            report.data_underrun = condition(ending.underrun, UAC2_EP_DATA_UNDERRUN);
            for interface in &self.interfaces {
                if let Err(error) = self.usb.set_interface(*interface, 0) {
                    warn!("idle interface {interface}: {error}");
                }
            }
        }
        outcome?;
        info!(
            "stream ended: {} frames in {:.3} s, feedback mean {:?} Hz ({:?} ppm), errors {} short {} starved {} underrun frames {}, interrupt errors {} ignored {}",
            report.frames,
            report.elapsed.as_secs_f64(),
            report.feedback_mean_hz,
            report.feedback_ppm(),
            report.packet_errors,
            report.short_packets,
            report.starved,
            report.underrun_frames,
            report.interrupt_errors,
            report.interrupts_ignored
        );
        if report.data_overrun == Some(true) || report.data_underrun == Some(true) {
            warn!(
                "the endpoint reports data overrun {:?}, underrun {:?}",
                report.data_overrun, report.data_underrun
            );
        }
        Ok(report)
    }

    /// Summary of the stream so far; the final one once it has ended.
    pub fn report(&self) -> Report {
        let elapsed = self.started.elapsed();
        let stats = &self.stats;
        let load = |counter: &AtomicU64| counter.load(Ordering::Acquire);
        let high_speed = self.confirmation.high_speed;
        let accepted = load(&stats.feedback_accepted);
        let measured = load(&stats.feedback_measured);
        let hz = |value: f64| (measured > 0).then(|| q16_to_hz(value, high_speed));
        let shift = stats.feedback_shift.load(Ordering::Acquire);
        Report {
            confirmation: self.confirmation.clone(),
            elapsed,
            frames: load(&stats.frames),
            bytes: load(&stats.bytes),
            urbs: load(&stats.urbs),
            packet_errors: load(&stats.packet_errors),
            short_packets: load(&stats.short_packets),
            starved: load(&stats.starved),
            min_headroom_ms: stats.min_headroom_us.load(Ordering::Acquire) as f64 / 1000.0,
            underrun_frames: load(&stats.underrun_frames),
            clamped: load(&stats.clamped),
            interrupt_errors: load(&stats.interrupt_errors),
            interrupts_ignored: load(&stats.interrupts_ignored),
            feedback_accepted: accepted,
            feedback_rejected: load(&stats.feedback_rejected),
            feedback_shift: (shift != i64::MIN).then_some(shift as i32),
            feedback_mean_hz: hz(load(&stats.feedback_sum) as f64 / measured.max(1) as f64),
            feedback_min_hz: hz(load(&stats.feedback_min) as f64),
            feedback_max_hz: hz(load(&stats.feedback_max) as f64),
            data_overrun: None,
            data_underrun: None,
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if self.running.is_some() {
            self.stop.store(true, Ordering::Release);
            if let Err(error) = self.finish() {
                warn!("stream dropped: {error}");
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Out,
    Feedback,
    Implicit,
    Interrupt,
}

struct Slot {
    urb: Box<IsoUrb>,
    buffer: Vec<u8>,
    kind: Kind,
    in_flight: bool,
}

struct Engine {
    usb: Arc<UsbFs>,
    plan: Plan,
    source: Box<dyn Source>,
    /// Wakes the notifier with what the interrupt endpoint reports.
    waker: Option<Waker>,
    /// The interrupt endpoint is polled: until a transfer is cancelled or
    /// cannot be submitted.
    interrupt_polled: bool,
    stop: Arc<AtomicBool>,
    stats: Arc<Stats>,
    slots: Vec<Slot>,
    batch: Vec<usize>,
    out_packets: usize,
    in_packets: usize,
    sizer: PacketSizer,
    feedback: Feedback,
    out_in_flight: usize,
    /// DoP marker phase of the next frame on the wire.
    dop_phase: usize,
    ending: bool,
    urb_time: Duration,
    urbs_reaped: u64,
    logged_errors: usize,
    reaped_at: Instant,
    /// When the audio queued so far will have played out.
    drained_at: Option<Instant>,
    /// Until when the DAC locks on the stream.
    locked_at: Instant,
    /// With implicit feedback: the OUT URBs waiting for the sizes of a
    /// capture URB, the sizes waiting for an OUT URB, and the capture URBs
    /// still to ignore.
    ready: VecDeque<usize>,
    infos: VecDeque<PacketInfo>,
    capture_skip: u32,
    /// Frames of the warm-up still to play.
    warm_up_frames: u64,
}

/// Packet errors logged per stream; the counters keep counting.
const LOGGED_ERRORS: usize = 8;

/// Feedback URBs kept in flight: while one is reaped and submitted again,
/// the others keep the feedback endpoint polled at every interval, also
/// while the thread is held up.
const FEEDBACK_URBS: usize = 8;

/// Lateness of a submission that counts as the DAC running dry: more than
/// the jitter between a URB completing and the engine reaping it.
const STARVED_AFTER: Duration = Duration::from_millis(1);

/// How long the DAC stays without audio while the capture endpoint that
/// paces the stream sends no data, before the stream fails.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(1);

impl Engine {
    fn new(
        usb: Arc<UsbFs>,
        plan: Plan,
        source: Box<dyn Source>,
        waker: Option<Waker>,
        stop: Arc<AtomicBool>,
        stats: Arc<Stats>,
    ) -> Self {
        let out_packets = plan.urb_packets.clamp(1, MAX_ISO_PACKETS);
        let urb_time = packet_interval(plan.high_speed, plan.interval_shift) * out_packets as u32;
        let out_urbs = plan.urbs;
        let mut slots = Vec::new();
        let prefix = if plan.length_prefix { 4 } else { 0 };
        let out_bytes = out_packets * (plan.max_frames as usize * plan.frame_bytes + prefix);
        for _ in 0..out_urbs {
            slots.push(Slot::new(Kind::Out, out_bytes));
        }
        let mut in_packets = 0;
        if let Some(feedback) = plan.feedback {
            in_packets = feedback.urb_packets;
            for _ in 0..FEEDBACK_URBS {
                slots.push(Slot::new(
                    Kind::Feedback,
                    in_packets * feedback.packet_bytes,
                ));
            }
        }
        // One capture URB for each OUT URB, as long: each tells the sizes of
        // one OUT URB, and the queue keeps its depth only while every OUT
        // URB finds its sizes.
        if let Some(implicit) = plan.implicit {
            in_packets = implicit.urb_packets;
            for _ in 0..out_urbs {
                slots.push(Slot::new(
                    Kind::Implicit,
                    in_packets * implicit.packet_bytes,
                ));
            }
        }
        if let Some(interrupt) = plan.interrupt.filter(|_| waker.is_some()) {
            slots.push(Slot::new(Kind::Interrupt, interrupt.packet_bytes));
        }
        info!(
            "queue: {out_urbs} OUT URBs of {out_packets} packets ({:.1} ms each, {:.1} ms in all), {} bytes per URB, {} input URBs of {in_packets} packets",
            urb_time.as_secs_f64() * 1e3,
            urb_time.as_secs_f64() * 1e3 * out_urbs as f64,
            out_bytes,
            slots.len() - out_urbs
        );
        stats.feedback_shift.store(i64::MIN, Ordering::Release);
        stats.feedback_min.store(u64::MAX, Ordering::Release);
        stats.min_headroom_us.store(i64::MAX, Ordering::Release);
        let batch = Vec::with_capacity(slots.len());
        let sizer = PacketSizer::new(
            plan.interval_shift,
            plan.max_frames,
            (plan.feedback.is_none() && plan.implicit.is_none()).then(|| {
                let packets = packets_per_second(plan.high_speed, plan.interval_shift);
                (plan.rate, packets)
            }),
        );
        let settle = match (plan.feedback, plan.implicit) {
            (Some(feedback), _) => {
                packets_per_second(plan.high_speed, feedback.interval_shift).into()
            }
            (None, Some(implicit)) => {
                u64::from(packets_per_second(plan.high_speed, implicit.interval_shift))
                    / in_packets as u64
            }
            (None, None) => 0,
        };
        let (fix, skipped) = plan.feedback.map_or((FeedbackFix::None, 0), |feedback| {
            (feedback.fix, feedback.skipped)
        });
        let feedback = Feedback::new(plan.nominal, plan.freq_max, settle, fix, skipped);
        let plan_lock_delay = plan.lock_delay;
        let capture_skip = plan.implicit.map_or(0, |implicit| implicit.skipped);
        let warm_up_frames = plan.warm_up_frames;
        if warm_up_frames > 0 {
            info!(
                "warm-up: {} ms of silence ({warm_up_frames} frames) before the audio",
                warm_up_frames * 1000 / u64::from(plan.rate)
            );
        }
        Engine {
            usb,
            plan,
            source,
            waker,
            interrupt_polled: true,
            stop,
            stats,
            slots,
            batch,
            out_packets,
            in_packets,
            sizer,
            feedback,
            out_in_flight: 0,
            dop_phase: 0,
            ending: false,
            urb_time,
            urbs_reaped: 0,
            logged_errors: 0,
            reaped_at: Instant::now(),
            drained_at: None,
            locked_at: Instant::now() + plan_lock_delay,
            ready: VecDeque::with_capacity(out_urbs),
            infos: VecDeque::with_capacity(out_urbs),
            capture_skip,
            warm_up_frames,
        }
    }

    fn run(&mut self) -> Result<()> {
        prepare_thread(&mut self.slots);
        let outcome = self.stream();
        match &outcome {
            Ok(()) => {}
            Err(Error::DeviceLost) => warn!("stream lost: the device is gone"),
            Err(error) => {
                warn!("stream failed: {error}");
                self.cancel_all();
            }
        }
        outcome
    }

    /// Runs the stream. The whole queue goes out at the start, at the rate
    /// in use, for every device; with implicit feedback, as Linux does
    /// after the start, each OUT URB then waits for a capture URB that
    /// tells its sizes (`snd_usb_queue_pending_output_urbs`).
    fn stream(&mut self) -> Result<()> {
        for index in 0..self.slots.len() {
            match self.slots[index].kind {
                Kind::Out if !self.ending => self.submit_out(index, None)?,
                Kind::Out => {}
                Kind::Feedback | Kind::Implicit => self.submit_in(index)?,
                Kind::Interrupt => self.submit_interrupt(index)?,
            }
        }
        loop {
            if self.ending && self.out_in_flight == 0 {
                self.cancel_all();
                return Ok(());
            }
            self.batch.clear();
            let first = self
                .usb
                .reap()
                .map_err(|error| Error::io("reap URB", error))?;
            self.reaped_at = Instant::now();
            self.collect(first)?;
            while let Some(urb) = self
                .usb
                .reap_now()
                .map_err(|error| Error::io("reap URB", error))?
            {
                self.collect(urb)?;
            }
            if self.stop.load(Ordering::Acquire) {
                self.cancel_all();
                return Ok(());
            }
            for position in 0..self.batch.len() {
                let index = self.batch[position];
                match self.slots[index].kind {
                    Kind::Out if self.plan.implicit.is_some() => self.ready.push_back(index),
                    Kind::Out if !self.ending => self.submit_out(index, None)?,
                    Kind::Out => {}
                    Kind::Feedback | Kind::Implicit => self.submit_in(index)?,
                    Kind::Interrupt if self.interrupt_polled => self.submit_interrupt(index)?,
                    Kind::Interrupt => {}
                }
            }
            while !self.ending && !self.ready.is_empty() && !self.infos.is_empty() {
                if let (Some(index), Some(info)) = (self.ready.pop_front(), self.infos.pop_front())
                {
                    self.submit_out(index, Some(info))?;
                }
            }
            if self.out_in_flight == 0
                && self
                    .drained_at
                    .is_some_and(|drained_at| self.reaped_at > drained_at + CAPTURE_TIMEOUT)
            {
                return Err(Error::CaptureSilent);
            }
        }
    }

    /// Takes a completed URB: checks an OUT one, decodes an input one.
    fn collect(&mut self, urb: *mut IsoUrb) -> Result<()> {
        // SAFETY: the kernel returns pointers this engine submitted; the user
        // context holds the slot index.
        let index = unsafe { (*urb).header.user_context } as usize;
        let slot = self
            .slots
            .get_mut(index)
            .ok_or_else(|| Error::Unsupported("unknown URB reaped".into()))?;
        slot.in_flight = false;
        let status = slot.urb.header.status;
        if status == -(rustix::io::Errno::NODEV.raw_os_error())
            || status == -(rustix::io::Errno::SHUTDOWN.raw_os_error())
        {
            return Err(Error::DeviceLost);
        }
        let packets = slot.urb.header.number_of_packets as usize;
        match slot.kind {
            Kind::Out => {
                self.out_in_flight -= 1;
                self.urbs_reaped += 1;
                self.drained_at = Some(self.reaped_at + self.urb_time * self.out_in_flight as u32);
                let mut errors = 0;
                let mut short = 0;
                for (number, packet) in slot.urb.packets[..packets].iter().enumerate() {
                    let failed = packet.status != 0;
                    let cut = !failed && packet.actual_length != packet.length;
                    errors += failed as u64;
                    short += cut as u64;
                    if (failed || cut) && self.logged_errors < LOGGED_ERRORS {
                        self.logged_errors += 1;
                        warn!(
                            "OUT URB {index} (reaped {}) packet {number}: status {} length {} sent {}",
                            self.urbs_reaped,
                            packet.status as i32,
                            packet.length,
                            packet.actual_length
                        );
                    }
                }
                if errors > 0 {
                    self.stats.packet_errors.fetch_add(errors, Ordering::AcqRel);
                }
                if short > 0 {
                    self.stats.short_packets.fetch_add(short, Ordering::AcqRel);
                }
                if status != 0 && !self.stop.load(Ordering::Acquire) {
                    self.stats.packet_errors.fetch_add(1, Ordering::AcqRel);
                }
            }
            Kind::Feedback => {
                let mut offset = 0;
                for packet in &slot.urb.packets[..packets] {
                    let actual = packet.actual_length as usize;
                    if packet.status == 0 && actual > 0 {
                        let bytes = &slot.buffer[offset..offset + actual];
                        self.feedback.update(bytes);
                    }
                    offset += packet.length as usize;
                }
                self.publish_feedback();
            }
            // As Linux (`snd_usb_mixer_interrupt`): a failed transfer is
            // submitted again, unless it was cancelled.
            Kind::Interrupt => {
                if status == 0 {
                    let actual =
                        (slot.urb.header.actual_length.max(0) as usize).min(slot.buffer.len());
                    if let Some(waker) = &self.waker {
                        let ignored = waker.take(&slot.buffer[..actual]);
                        if ignored > 0 {
                            self.stats
                                .interrupts_ignored
                                .fetch_add(ignored, Ordering::AcqRel);
                        }
                    }
                } else {
                    // A device that keeps failing the transfer counts it: the first ones go
                    // to the log, the total to the end of the stream.
                    self.stats.interrupt_errors.fetch_add(1, Ordering::AcqRel);
                    if self.logged_errors < LOGGED_ERRORS {
                        self.logged_errors += 1;
                        debug!("interrupt transfer failed: status {status}");
                    }
                    if status == -(rustix::io::Errno::NOENT.raw_os_error())
                        || status == -(rustix::io::Errno::CONNRESET.raw_os_error())
                    {
                        self.interrupt_polled = false;
                    }
                }
            }
            // As Linux (`snd_usb_handle_sync_urb`): a capture URB without
            // data tells nothing, unless the device wants an OUT URB anyway.
            Kind::Implicit => {
                if let Some(implicit) = self.plan.implicit {
                    if self.capture_skip > 0 {
                        self.capture_skip -= 1;
                    } else {
                        let mut info = PacketInfo {
                            packets,
                            frames: [0; MAX_ISO_PACKETS],
                        };
                        let mut bytes = 0;
                        for (frames, packet) in
                            info.frames.iter_mut().zip(&slot.urb.packets[..packets])
                        {
                            if packet.status == 0 {
                                bytes += packet.actual_length;
                                *frames = (packet.actual_length / implicit.frame_bytes as u32)
                                    .min(self.plan.max_frames);
                            }
                        }
                        if bytes > 0 || implicit.silence_on_empty {
                            if self.infos.len() < self.plan.urbs {
                                self.infos.push_back(info);
                            } else if self.logged_errors < LOGGED_ERRORS {
                                self.logged_errors += 1;
                                warn!(
                                    "implicit feedback: more capture URBs than OUT URBs, one dropped"
                                );
                            }
                        }
                        self.feedback.update_implicit(
                            info.frames[..packets].iter().sum(),
                            packets as u32,
                            implicit.interval_shift,
                        );
                        self.publish_feedback();
                    }
                }
            }
        }
        self.batch.push(index);
        Ok(())
    }

    fn publish_feedback(&self) {
        let stats = &self.stats;
        let feedback = &self.feedback;
        stats
            .feedback_accepted
            .store(feedback.accepted, Ordering::Release);
        stats
            .feedback_rejected
            .store(feedback.rejected, Ordering::Release);
        if feedback.measured > 0 {
            stats
                .feedback_min
                .store(feedback.min as u64, Ordering::Release);
            stats
                .feedback_max
                .store(feedback.max as u64, Ordering::Release);
            let mean = feedback.mean().unwrap_or_default();
            stats
                .feedback_sum
                .store((mean * feedback.measured as f64) as u64, Ordering::Release);
            stats
                .feedback_measured
                .store(feedback.measured, Ordering::Release);
        }
        stats.feedback_shift.store(
            feedback.shift().map_or(i64::MIN, i64::from),
            Ordering::Release,
        );
    }

    /// Fills and submits an OUT URB: of the sizes a capture URB told, when
    /// given, otherwise at the rate in use.
    fn submit_out(&mut self, index: usize, info: Option<PacketInfo>) -> Result<()> {
        let frame_bytes = self.plan.frame_bytes;
        let rate = self.feedback.value();
        let packets = info.map_or(self.out_packets, |info| info.packets.min(self.out_packets));
        let slot = &mut self.slots[index];
        let mut total = 0;
        for (number, packet) in slot.urb.packets[..packets].iter_mut().enumerate() {
            let told = info.map_or(0, |info| info.frames[number]);
            let frames = if self.plan.fill_max {
                self.plan.max_frames
            } else if told > 0 {
                told
            } else {
                self.sizer.next(rate)
            } as usize;
            *packet = IsoPacket {
                length: (frames * frame_bytes) as u32,
                actual_length: 0,
                status: 0,
            };
            total += frames * frame_bytes;
        }
        let buffer = &mut slot.buffer[..total];
        // The warm-up goes out before the audio.
        let warm = (self.warm_up_frames.min((total / frame_bytes) as u64) as usize) * frame_bytes;
        self.warm_up_frames -= (warm / frame_bytes) as u64;
        if warm > 0 && self.warm_up_frames == 0 {
            info!("warm-up: the last silence is queued, the audio follows");
        }
        self.plan
            .wire
            .fill_silence(&mut buffer[..warm], self.plan.channels);
        let audio = &mut buffer[warm..];
        let room = audio.len();
        let (written, end) = match self.source.fill(audio) {
            Fill::Data(written) => (written.min(room), false),
            Fill::End(written) => (written.min(room), true),
        };
        let written = written - written % frame_bytes;
        if written < room {
            self.plan
                .wire
                .fill_silence(&mut audio[written..], self.plan.channels);
            if !end && Instant::now() >= self.locked_at {
                self.stats
                    .underrun_frames
                    .fetch_add(((room - written) / frame_bytes) as u64, Ordering::AcqRel);
            }
        }
        if end {
            self.ending = true;
            if written == 0 && warm == 0 {
                return Ok(());
            }
        }
        self.dop_phase =
            self.plan
                .wire
                .continue_markers(buffer, self.plan.channels, self.dop_phase);
        self.source.submitted(&buffer[warm..warm + written]);
        self.plan.wire.to_wire_order(buffer);
        self.stats
            .frames
            .fetch_add((written / frame_bytes) as u64, Ordering::AcqRel);
        self.stats.bytes.fetch_add(written as u64, Ordering::AcqRel);
        self.stats.urbs.fetch_add(1, Ordering::AcqRel);
        self.stats
            .clamped
            .store(self.sizer.clamped, Ordering::Release);
        if self.plan.length_prefix {
            let mut end = total;
            for number in (0..packets).rev() {
                let length = slot.urb.packets[number].length as usize;
                let start = end - length;
                let at = start + 4 * number;
                slot.buffer.copy_within(start..end, at + 4);
                slot.buffer[at..at + 4].copy_from_slice(&(length as u32).to_le_bytes());
                slot.urb.packets[number].length += 4;
                end = start;
            }
            total += 4 * packets;
        }
        slot.prepare(self.plan.endpoint, total, packets, index);
        let now = Instant::now();
        if let Some(drained_at) = self.drained_at.filter(|_| self.urbs_reaped > 0) {
            let headroom = if drained_at >= now {
                (drained_at - now).as_micros() as i64
            } else {
                -((now - drained_at).as_micros() as i64)
            };
            self.stats
                .min_headroom_us
                .fetch_min(headroom, Ordering::AcqRel);
            if now > drained_at + STARVED_AFTER && now >= self.locked_at {
                self.stats.starved.fetch_add(1, Ordering::AcqRel);
            }
        }
        self.drained_at = Some(
            self.drained_at
                .map_or(now, |drained_at| drained_at.max(now))
                + self.urb_time,
        );
        // SAFETY: the URB and its buffer live in the slot, boxed and never
        // resized, until the engine ends after reaping or losing it.
        unsafe { self.usb.submit(&raw mut *slot.urb) }
            .map_err(|error| Error::io("submit OUT URB", error))?;
        slot.in_flight = true;
        self.out_in_flight += 1;
        Ok(())
    }

    fn submit_in(&mut self, index: usize) -> Result<()> {
        let (endpoint, packet_bytes) = match self.slots[index].kind {
            Kind::Feedback => self.plan.feedback.map(|f| (f.endpoint, f.packet_bytes)),
            _ => self.plan.implicit.map(|i| (i.endpoint, i.packet_bytes)),
        }
        .ok_or_else(|| Error::Unsupported("input URB without an endpoint".into()))?;
        let packets = self.in_packets;
        let slot = &mut self.slots[index];
        for packet in &mut slot.urb.packets[..packets] {
            *packet = IsoPacket {
                length: packet_bytes as u32,
                actual_length: 0,
                status: 0,
            };
        }
        slot.prepare(endpoint, packets * packet_bytes, packets, index);
        // SAFETY: as for the OUT URBs.
        unsafe { self.usb.submit(&raw mut *slot.urb) }
            .map_err(|error| Error::io("submit input URB", error))?;
        slot.in_flight = true;
        Ok(())
    }

    /// Submits the URB of the interrupt endpoint. A failure stops the
    /// polling of the endpoint and the stream goes on; a lost device ends
    /// the stream.
    fn submit_interrupt(&mut self, index: usize) -> Result<()> {
        let Some(interrupt) = self.plan.interrupt else {
            return Ok(());
        };
        let slot = &mut self.slots[index];
        slot.prepare(interrupt.endpoint, interrupt.packet_bytes, 0, index);
        slot.urb.header.urb_type = URB_TYPE_INTERRUPT;
        slot.urb.header.flags = 0;
        // SAFETY: as for the OUT URBs.
        match unsafe { self.usb.submit(&raw mut *slot.urb) }
            .map_err(|error| Error::io("submit interrupt URB", error))
        {
            Ok(()) => slot.in_flight = true,
            Err(Error::DeviceLost) => return Err(Error::DeviceLost),
            Err(error) => {
                self.interrupt_polled = false;
                warn!("interrupt endpoint not polled: {error}");
            }
        }
        Ok(())
    }

    /// Cancels every URB in flight and waits for each to come back.
    fn cancel_all(&mut self) {
        for slot in &mut self.slots {
            if slot.in_flight {
                // SAFETY: the URB was submitted through this descriptor.
                if let Err(error) = unsafe { self.usb.discard(&raw mut *slot.urb) } {
                    debug!("discard URB: {error}");
                }
            }
        }
        while self.slots.iter().any(|slot| slot.in_flight) {
            match self.usb.reap() {
                Ok(urb) => {
                    // SAFETY: as in `collect`.
                    let index = unsafe { (*urb).header.user_context } as usize;
                    if let Some(slot) = self.slots.get_mut(index) {
                        slot.in_flight = false;
                    }
                }
                Err(error) => {
                    debug!("reap while cancelling: {error}");
                    return;
                }
            }
        }
    }
}

// SAFETY: the pointers in the URB header point into the slot's own buffer
// or carry its index; the slot moves to the streaming thread as a whole and
// only that thread touches it.
unsafe impl Send for Slot {}

impl Slot {
    fn new(kind: Kind, bytes: usize) -> Self {
        let urb = Box::new(IsoUrb {
            header: UrbHeader {
                urb_type: URB_TYPE_ISO,
                endpoint: 0,
                status: 0,
                flags: 0,
                buffer: std::ptr::null_mut(),
                buffer_length: 0,
                actual_length: 0,
                start_frame: 0,
                number_of_packets: 0,
                error_count: 0,
                signr: 0,
                user_context: std::ptr::null_mut(),
            },
            packets: [IsoPacket::default(); MAX_ISO_PACKETS],
        });
        Slot {
            urb,
            buffer: vec![0; bytes.max(1)],
            kind,
            in_flight: false,
        }
    }

    fn prepare(&mut self, endpoint: u8, bytes: usize, packets: usize, index: usize) {
        let header = &mut self.urb.header;
        header.urb_type = URB_TYPE_ISO;
        header.endpoint = endpoint;
        header.status = 0;
        header.flags = URB_ISO_ASAP;
        header.buffer = self.buffer.as_mut_ptr().cast();
        header.buffer_length = bytes as i32;
        header.actual_length = 0;
        header.start_frame = 0;
        header.number_of_packets = packets as i32;
        header.error_count = 0;
        header.signr = 0;
        header.user_context = index as *mut std::ffi::c_void;
    }
}

/// Raises the priority of the streaming thread as far as an unprivileged
/// process may, and locks its buffers in memory.
fn prepare_thread(slots: &mut [Slot]) {
    // On Linux the nice value belongs to the calling thread.
    match rustix::process::setpriority_process(None, -19) {
        Ok(()) => info!("streaming thread at nice -19"),
        Err(error) => warn!("streaming thread keeps its priority: {error}"),
    }
    let mut locked = 0;
    for slot in slots.iter_mut() {
        let urb: *mut IsoUrb = &raw mut *slot.urb;
        // SAFETY: both ranges are owned allocations that outlive the stream.
        let result = unsafe {
            rustix::mm::mlock(urb.cast(), size_of::<IsoUrb>()).and_then(|()| {
                rustix::mm::mlock(slot.buffer.as_mut_ptr().cast(), slot.buffer.len())
            })
        };
        match result {
            Ok(()) => locked += 1,
            Err(error) => {
                warn!("buffers not locked in memory: {error}");
                break;
            }
        }
    }
    debug!("{locked} of {} URBs locked in memory", slots.len());
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use luxoutput_pack::{DOP_MARKERS, DSD_SILENCE};
    use rustix::io::Errno;

    use super::*;
    use crate::audio::UacVersion;
    use crate::feedback::nominal_q16;
    use crate::usbfs::fake::{FakeDac, Script, repeated};

    /// The OUT endpoint of the plans, and the input endpoint that paces them.
    const OUT: u8 = 0x01;
    const PACER: u8 = 0x82;

    /// Four URBs of 8 packets, of 16-bit stereo paced by the host.
    fn plan(rate: u32, high_speed: bool) -> Plan {
        let nominal = nominal_q16(rate, high_speed);
        let freq_max = nominal + nominal / 2;
        Plan {
            interface: 1,
            endpoint: OUT,
            frame_bytes: 4,
            channels: 2,
            wire: WireFormat::Pcm {
                subslot: 2,
                bits: 16,
                big_endian: false,
            },
            high_speed,
            interval_shift: 0,
            max_frames: freq_max.div_ceil(1 << 16),
            fill_max: false,
            urbs: 4,
            urb_packets: 8,
            rate,
            nominal,
            freq_max,
            length_prefix: false,
            lock_delay: Duration::ZERO,
            warm_up_frames: 0,
            feedback: None,
            implicit: None,
            interrupt: None,
        }
    }

    const FEEDBACK: FeedbackPlan = FeedbackPlan {
        endpoint: PACER,
        packet_bytes: 4,
        interval_shift: 3,
        urb_packets: 32,
        fix: FeedbackFix::None,
        skipped: 0,
    };

    /// A capture endpoint of frames twice as large as those of [`plan`].
    const IMPLICIT: ImplicitPlan = ImplicitPlan {
        interface: 2,
        endpoint: PACER,
        packet_bytes: 128,
        frame_bytes: 8,
        interval_shift: 0,
        urb_packets: 8,
        skipped: 0,
        silence_on_empty: false,
    };

    /// Starts `plan` on `dac`.
    fn start(dac: &FakeDac, plan: Plan, source: Box<dyn Source>) -> Stream {
        let usb = Arc::new(dac.plug());
        let urb_duration =
            packet_interval(plan.high_speed, plan.interval_shift) * plan.urb_packets as u32;
        let confirmation = Confirmation {
            format: Format::Pcm {
                rate: plan.rate,
                bits: 16,
            },
            wire: plan.wire,
            channels: plan.channels as u8,
            interface: plan.interface,
            alt_setting: 1,
            clock_rate: plan.rate,
            clock_rate_read: plan.rate,
            clock_read_back: true,
            clock_valid: None,
            active_alt_setting: None,
            high_speed: plan.high_speed,
            feedback: FeedbackMode::None,
            urb_duration,
            queue: urb_duration * plan.urbs as u32,
        };
        let ending = Ending {
            controls: Controls::new(usb.clone(), UacVersion::V2, 0, Duration::ZERO),
            endpoint: plan.endpoint,
            overrun: false,
            underrun: false,
        };
        Stream::start(usb, plan, confirmation, source, None, ending, &ThreadRunner).unwrap()
    }

    /// Runs `end`, which ends a stream, and fails when the stream hangs.
    fn ended<T: Send + 'static>(end: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, outcome) = mpsc::channel();
        std::thread::spawn(move || sender.send(end()));
        outcome
            .recv_timeout(Duration::from_secs(10))
            .expect("the stream ends")
    }

    /// Plays `source` to its end.
    fn play(dac: &FakeDac, plan: Plan, source: Box<dyn Source>) -> Result<Report> {
        let stream = start(dac, plan, source);
        ended(|| stream.wait())
    }

    /// Frames of 4 bytes that carry their number, from 1 to `last`.
    struct Numbered {
        next: u32,
        last: u32,
    }

    impl Source for Numbered {
        fn fill(&mut self, out: &mut [u8]) -> Fill {
            let mut written = 0;
            for (frame, number) in out.as_chunks_mut().0.iter_mut().zip(self.next..=self.last) {
                *frame = number.to_le_bytes();
                written += 4;
                self.next += 1;
            }
            if self.next > self.last {
                Fill::End(written)
            } else {
                Fill::Data(written)
            }
        }
    }

    fn numbered(last: u32) -> Numbered {
        Numbered { next: 1, last }
    }

    /// The numbers of the frames in `audio`; silence is 0.
    fn numbers(audio: &[u8]) -> Vec<u32> {
        let frames = audio.as_chunks::<4>().0.iter();
        frames.map(|frame| u32::from_le_bytes(*frame)).collect()
    }

    /// Checks that `audio` is the frames up to `last`, each once and in order, then silence.
    #[track_caller]
    fn assert_whole(audio: &[u8], last: u32) {
        let frames = numbers(audio);
        let (played, padding) = frames.split_at(last as usize);
        assert!(played.iter().copied().eq(1..=last));
        assert!(padding.iter().all(|frame| *frame == 0));
    }

    #[test]
    fn every_frame_goes_out_once_in_packets_of_the_nominal_rate() {
        for (rate, high_speed, last) in [
            (48_000, true, 1000),
            (44_100, true, 1000),
            (48_000, false, 3000),
            (44_100, false, 3000),
        ] {
            let dac = FakeDac::e1da();
            let source = Box::new(numbered(last));
            let report = play(&dac, plan(rate, high_speed), source).unwrap();
            let state = dac.state();
            assert_whole(&state.sent, last);
            // After each packet the DAC has the whole frames of the time gone by.
            let mut bytes = 0;
            for (packets, packet) in (1..).zip(&state.packets) {
                bytes += packet;
                let per_second = if high_speed { 8000 } else { 1000 };
                assert_eq!(bytes, packets * rate as usize / per_second * 4);
            }
            assert_eq!(report.frames, u64::from(last));
            assert_eq!(report.underrun_frames, 0);
        }
    }

    #[test]
    fn packets_follow_a_plausible_feedback_within_the_endpoint() {
        /// Feedback in Q16.16, as high speed carries it.
        fn high(frames: f64) -> Vec<u8> {
            ((frames * 65536.0) as u32).to_le_bytes().to_vec()
        }
        // Feedback in 10.14, as full speed carries it.
        let full = ((44.5 * 16384.0) as u32).to_le_bytes()[..3].to_vec();
        // The feedback, the frames a packet holds, the frames of 64 packets, and the rate reported.
        for (rate, high_speed, replies, holds, frames, hz) in [
            (48_000, true, vec![high(6.5)], 9, 416, Some(52_000.0)),
            (44_100, false, vec![full], 67, 2848, Some(44_500.0)),
            (48_000, true, vec![high(6.5), high(18.0)], 9, 416, None),
            (48_000, true, vec![high(7.5)], 7, 448, Some(60_000.0)),
        ] {
            let dac = FakeDac::e1da();
            let implausible = replies.len() > 1;
            dac.state().replies.insert(PACER, replies.into());
            let paced = Plan {
                max_frames: holds,
                feedback: Some(FEEDBACK),
                ..plan(rate, high_speed)
            };
            let last = frames * 5;
            let report = play(&dac, paced, Box::new(numbered(last))).unwrap();
            let state = dac.state();
            assert_whole(&state.sent, last);
            let settled = &state.packets[state.packets.len() - 64..];
            assert_eq!(settled.iter().sum::<usize>(), frames as usize * 4);
            let largest = state.packets.iter().max().unwrap() / 4;
            assert!(largest <= holds as usize);
            assert_eq!(report.clamped > 0, holds == 7);
            assert_eq!(report.feedback_rejected > 0, implausible);
            assert_eq!(report.feedback_mean_hz.map(f64::round), hz);
        }
    }

    #[test]
    fn packets_follow_those_of_the_capture_endpoint() {
        let dac = FakeDac::e1da();
        // An empty packet goes out at the nominal rate, one too large as large as they go.
        let told = [(7, 7), (5, 5), (0, 6), (6, 6), (12, 9)];
        let captured = told.iter().map(|(frames, _)| vec![0; frames * 8]);
        let captured = captured.cycle().take(1000).collect();
        dac.state().replies.insert(PACER, captured);
        let paced = Plan {
            implicit: Some(ImplicitPlan {
                skipped: 2,
                ..IMPLICIT
            }),
            ..plan(48_000, true)
        };
        play(&dac, paced, Box::new(numbered(2000))).unwrap();
        let state = dac.state();
        assert_whole(&state.sent, 2000);
        // The queue goes out at the nominal rate, then each packet follows one captured, from
        // the third capture URB on.
        let (queue, following) = state.packets.split_at(4 * 8);
        assert!(queue.iter().all(|bytes| *bytes == 6 * 4));
        let expected = told.iter().map(|(_, frames)| frames * 4).cycle();
        assert!(
            following
                .iter()
                .copied()
                .eq(expected.skip(2 * 8).take(following.len()))
        );
        assert!(!following.is_empty());
        assert_eq!(state.selected, [(1, 0), (2, 0)]);
    }

    #[test]
    fn the_warm_up_plays_before_the_first_frame() {
        let dac = FakeDac::e1da();
        let warm = Plan {
            warm_up_frames: 101,
            ..plan(48_000, true)
        };
        let report = play(&dac, warm, Box::new(numbered(500))).unwrap();
        let state = dac.state();
        let (warm_up, audio) = state.sent.split_at(101 * 4);
        assert!(warm_up.iter().all(|byte| *byte == 0));
        assert_whole(audio, 500);
        assert_eq!((report.frames, report.underrun_frames), (500, 0));
    }

    #[test]
    fn dop_markers_alternate_across_the_silence() {
        let dac = FakeDac::e1da();
        // An odd number of frames in each URB, 45, so that the markers cross them out of step.
        let dop = Plan {
            wire: WireFormat::Dop { subslot: 4 },
            frame_bytes: 8,
            warm_up_frames: 101,
            ..plan(45_000, true)
        };
        let mut turn = 0;
        let source = Script(move |out: &mut [u8]| {
            turn += 1;
            out.fill(0x11);
            match turn {
                5 => Fill::Data(8),
                8 => Fill::End(8),
                _ => Fill::Data(out.len()),
            }
        });
        play(&dac, dop, Box::new(source)).unwrap();
        let state = dac.state();
        let samples: Vec<_> = state.sent.chunks(4).collect();
        for (index, sample) in samples.iter().enumerate() {
            assert_eq!(sample[3], DOP_MARKERS[index / 2 % 2]);
        }
        // The warm-up, and all but one frame of the 45 of the fifth and the eighth URB.
        let idle = samples.iter().filter(|sample| sample[1] == DSD_SILENCE);
        assert_eq!(idle.count(), (101 + 44 + 44) * 2);
    }

    #[test]
    fn a_gap_counts_once_the_dac_has_locked() {
        for (lock_delay, counts) in [(Duration::ZERO, true), (Duration::from_secs(3600), false)] {
            let dac = FakeDac::e1da();
            let locking = Plan {
                lock_delay,
                ..plan(48_000, true)
            };
            let mut frames = numbered(1000);
            let mut turn = 0;
            // The sixth URB comes empty, and after the 4 ms of the queue have played out.
            let source = Script(move |out: &mut [u8]| {
                turn += 1;
                if turn == 6 {
                    std::thread::sleep(Duration::from_millis(20));
                    return Fill::Data(0);
                }
                frames.fill(out)
            });
            let report = play(&dac, locking, Box::new(source)).unwrap();
            let mut sent = std::mem::take(&mut dac.state().sent);
            let gap = sent.drain(5 * 48 * 4..6 * 48 * 4);
            assert!(gap.into_iter().all(|byte| byte == 0));
            assert_whole(&sent, 1000);
            assert_eq!(report.underrun_frames, if counts { 48 } else { 0 });
            assert_eq!(report.starved > 0, counts);
        }
    }

    #[test]
    fn each_packet_tells_its_length_where_the_device_asks() {
        let dac = FakeDac::e1da();
        let prefixed = Plan {
            length_prefix: true,
            ..plan(44_100, true)
        };
        play(&dac, prefixed, Box::new(numbered(500))).unwrap();
        let state = dac.state();
        let mut sent = state.sent.as_slice();
        let mut audio = Vec::new();
        for bytes in &state.packets {
            let (packet, rest) = sent.split_at(*bytes);
            let (length, frames) = packet.split_at(4);
            assert_eq!(length, (frames.len() as u32).to_le_bytes());
            audio.extend_from_slice(frames);
            sent = rest;
        }
        assert_whole(&audio, 500);
    }

    #[test]
    fn packets_that_fail_or_go_out_short_are_counted() {
        let dac = FakeDac::e1da();
        dac.state().mishaps = [(9, (Some(Errno::XDEV), 0)), (20, (None, 8))].into();
        let report = play(&dac, plan(48_000, true), Box::new(numbered(1000))).unwrap();
        assert_eq!((report.packet_errors, report.short_packets), (1, 1));
        assert!(!report.clean());
        // The audio goes on: only the 6 frames of the first and the last 4 of the second miss.
        let lost = |frame: &u32| (55..=60).contains(frame) || (123..=126).contains(frame);
        let mut heard = numbers(&dac.state().sent);
        heard.retain(|frame| *frame != 0);
        assert!(
            heard
                .into_iter()
                .eq((1..=1000).filter(|frame| !lost(frame)))
        );
    }

    #[test]
    fn a_refused_urb_ends_the_stream_with_its_error() {
        // Refused while the queue fills, and once it plays.
        for (taken, cancelled) in [(2, 2), (20, 3)] {
            let dac = FakeDac::e1da();
            dac.state().refusing = Some((OUT, taken, Errno::NOSPC));
            let outcome = play(&dac, plan(48_000, true), repeated(0x11, usize::MAX));
            assert!(matches!(
                outcome,
                Err(Error::Io { operation: "submit OUT URB", source })
                    if source.raw_os_error() == Some(Errno::NOSPC.raw_os_error())
            ));
            let state = dac.state();
            assert_eq!((state.in_flight.len(), state.cancelled), (0, cancelled));
            assert_eq!(state.selected, [(1, 0)]);
        }
        let dac = FakeDac::e1da();
        dac.state().refusing = Some((OUT, 20, Errno::NODEV));
        let outcome = play(&dac, plan(48_000, true), repeated(0x11, usize::MAX));
        assert!(matches!(outcome, Err(Error::DeviceLost)));
        assert_eq!(dac.state().selected, []);
    }

    #[test]
    fn a_source_that_panics_ends_the_stream_with_every_urb_back() {
        let dac = FakeDac::e1da();
        let mut urbs = 0;
        let source = Script(move |out: &mut [u8]| {
            urbs += 1;
            assert!(urbs < 10, "the source fails");
            Fill::Data(out.len())
        });
        let outcome = play(&dac, plan(48_000, true), Box::new(source));
        assert!(matches!(outcome, Err(Error::Unsupported(_))));
        let state = dac.state();
        assert_eq!((state.in_flight.len(), state.cancelled), (0, 3));
        assert_eq!(state.selected, [(1, 0)]);
    }

    #[test]
    fn a_stream_stopped_or_dropped_takes_back_every_urb() {
        let ends: [fn(Stream); 2] = [|stream| assert!(stream.stop().is_ok()), drop];
        for end in ends {
            let dac = FakeDac::e1da();
            let paced = Plan {
                feedback: Some(FEEDBACK),
                ..plan(48_000, true)
            };
            let stream = start(&dac, paced, repeated(0x11, usize::MAX));
            ended(move || end(stream));
            let state = dac.state();
            // The one reaped before the loop sees the stop is not cancelled.
            let urbs = 4 + FEEDBACK_URBS;
            assert_eq!((state.in_flight.len(), state.cancelled), (0, urbs - 1));
            assert_eq!(state.selected, [(1, 0)]);
        }
    }

    #[test]
    fn a_capture_endpoint_without_data_ends_the_stream() {
        let paced = Plan {
            implicit: Some(IMPLICIT),
            ..plan(48_000, true)
        };
        let outcome = play(&FakeDac::e1da(), paced, repeated(0, usize::MAX));
        assert!(matches!(outcome, Err(Error::CaptureSilent)));
    }
}
