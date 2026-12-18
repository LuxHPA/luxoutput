// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Bench for the USB Audio Class driver on Linux.
//!
//! It opens a DAC by vendor and product id from `/dev/bus/usb`, plays raw
//! files through `luxoutput-uac` and prints, for every stream, what the
//! device confirmed and what reached it: the SHA-256 of the audio bytes
//! submitted in URBs, the rate the DAC reported, and every error counter.
//!
//! ```text
//! uac-bench info VID:PID [FIXTURE_DIR]
//! uac-bench play VID:PID [--volume DB] [--latency MS] [--packets default|large|one|two] [--starve SECS:MS] [--recover SECS] JOB...
//! uac-bench volume VID:PID DB...
//! uac-bench gen-pcm RATE BITS SECS OUT
//! ```
//!
//! A job is `pcm:RATE:BITS:FILE:SECS`, `dop:DSD_RATE:FILE:SECS` or
//! `dsd:DSD_RATE:FILE:SECS`. PCM files hold little-endian stereo samples of
//! BITS/8 bytes; DSD files hold byte-interleaved stereo DSD, MSB first.
//! Files shorter than the job are played in a loop.
//!
//! Before each job the hardware volume of the DAC goes to its minimum, or
//! to `--volume DB`, and the rest of the playback path to neutral; a DAC
//! whose hardware volume cannot be set does not play.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use log::{LevelFilter, Log, Metadata, Record, error, info};
use luxoutput_pack::{DopPacker, NativePacker, WireFormat, repack};
use luxoutput_uac::{
    Buffer, BusSpeed, Error, Fill, Format, Packets, Report, Source, StreamConfig, UacDevice,
};
use sha2::{Digest, Sha256};

const CHANNELS: usize = 2;

struct Logger {
    start: Instant,
    level: LevelFilter,
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= self.level
    }

    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            eprintln!(
                "{:10.3} {:5} {}",
                self.start.elapsed().as_secs_f64(),
                record.level(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}

fn init_logging() {
    let level = match std::env::var("LUXDROID_LOG").as_deref() {
        Ok("debug") => LevelFilter::Debug,
        Ok("trace") => LevelFilter::Trace,
        _ => LevelFilter::Info,
    };
    let logger = Box::leak(Box::new(Logger {
        start: Instant::now(),
        level,
    }));
    if log::set_logger(logger).is_ok() {
        log::set_max_level(level);
    }
}

fn parse_id(text: &str) -> Result<(u16, u16), String> {
    let (vendor, product) = text.split_once(':').ok_or("expected VID:PID")?;
    let parse = |hex: &str| u16::from_str_radix(hex, 16).map_err(|e| format!("{hex}: {e}"));
    Ok((parse(vendor)?, parse(product)?))
}

/// The usbfs node of the first device with the id.
fn find_device(vendor: u16, product: u16) -> Option<PathBuf> {
    let read = |dir: &Path, name: &str| {
        fs::read_to_string(dir.join(name))
            .ok()
            .map(|s| s.trim().to_string())
    };
    for entry in fs::read_dir("/sys/bus/usb/devices").ok()?.flatten() {
        let dir = entry.path();
        let id = |name| read(&dir, name).and_then(|s| u16::from_str_radix(&s, 16).ok());
        if id("idVendor") == Some(vendor) && id("idProduct") == Some(product) {
            let bus: u32 = read(&dir, "busnum")?.parse().ok()?;
            let device: u32 = read(&dir, "devnum")?.parse().ok()?;
            return Some(PathBuf::from(format!("/dev/bus/usb/{bus:03}/{device:03}")));
        }
    }
    None
}

fn open(vendor: u16, product: u16) -> Result<UacDevice, String> {
    let path =
        find_device(vendor, product).ok_or(format!("no device {vendor:04x}:{product:04x}"))?;
    info!("opening {}", path.display());
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    UacDevice::open(OwnedFd::from(file), BusSpeed::Automatic).map_err(|e| e.to_string())
}

#[derive(Clone, Debug)]
struct Job {
    format: Format,
    file: PathBuf,
    secs: f64,
}

fn parse_job(text: &str) -> Result<Job, String> {
    let parts: Vec<&str> = text.split(':').collect();
    let number = |s: &str| s.parse::<u32>().map_err(|e| format!("{s}: {e}"));
    let secs = |s: &str| s.parse::<f64>().map_err(|e| format!("{s}: {e}"));
    match parts.as_slice() {
        ["pcm", rate, bits, file, duration] => Ok(Job {
            format: Format::Pcm {
                rate: number(rate)?,
                bits: number(bits)? as u8,
            },
            file: file.into(),
            secs: secs(duration)?,
        }),
        ["dop", rate, file, duration] => Ok(Job {
            format: Format::Dop {
                rate: number(rate)?,
            },
            file: file.into(),
            secs: secs(duration)?,
        }),
        ["dsd", rate, file, duration] => Ok(Job {
            format: Format::Dsd {
                rate: number(rate)?,
            },
            file: file.into(),
            secs: secs(duration)?,
        }),
        _ => Err(format!("bad job {text}")),
    }
}

enum Packing {
    Pcm { in_width: u8, subslot: u8, bits: u8 },
    Dop(DopPacker),
    Native(NativePacker),
}

/// Plays a file held in memory, in a loop, and hashes what it submits.
struct FileSource {
    data: Vec<u8>,
    position: usize,
    remaining: u64,
    packing: Packing,
    in_frame: usize,
    out_frame: usize,
    hasher: Sha256,
    report: std::sync::mpsc::Sender<String>,
    starve: Option<(Instant, Duration)>,
}

/// Packs `input` into `out` and returns the wire frames written.
fn produce(packing: &mut Packing, out_frame: usize, input: &[u8], out: &mut [u8]) -> usize {
    match packing {
        Packing::Pcm {
            in_width,
            subslot,
            bits,
        } => repack(input, *in_width, *subslot, *bits, out) / out_frame,
        Packing::Dop(packer) => packer.pack(input, out),
        Packing::Native(packer) => packer.pack(input, out),
    }
}

impl Source for FileSource {
    fn fill(&mut self, out: &mut [u8]) -> Fill {
        if let Some((at, pause)) = self.starve
            && Instant::now() >= at
        {
            self.starve = None;
            info!("starving the queue for {} ms", pause.as_millis());
            std::thread::sleep(pause);
        }
        let mut written = 0;
        while written + self.out_frame <= out.len() && self.remaining > 0 {
            let frames_out = (out.len() - written) / self.out_frame;
            let frames_left = (self.data.len() - self.position) / self.in_frame;
            let frames = frames_out
                .min(frames_left)
                .min((self.remaining / self.in_frame as u64) as usize);
            if frames == 0 {
                break;
            }
            let input = &self.data[self.position..self.position + frames * self.in_frame];
            let output = &mut out[written..written + frames * self.out_frame];
            let done = produce(&mut self.packing, self.out_frame, input, output);
            written += done * self.out_frame;
            self.position += done * self.in_frame;
            self.remaining -= (done * self.in_frame) as u64;
            if self.position + self.in_frame > self.data.len() {
                self.position = 0;
            }
        }
        if self.remaining < self.in_frame as u64 {
            Fill::End(written)
        } else {
            Fill::Data(written)
        }
    }

    fn submitted(&mut self, data: &[u8]) {
        self.hasher.update(data);
    }
}

impl Drop for FileSource {
    fn drop(&mut self) {
        let digest = std::mem::take(&mut self.hasher).finalize();
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let _ = self.report.send(hex);
    }
}

fn input_frame(format: Format) -> usize {
    match format {
        Format::Pcm { bits, .. } => (bits as usize).div_ceil(8) * CHANNELS,
        Format::Dop { .. } => 2 * CHANNELS,
        Format::Dsd { .. } => CHANNELS,
    }
}

/// Input bytes a job plays: its duration in the input layout.
fn job_bytes(job: &Job) -> u64 {
    let frame = input_frame(job.format) as u64;
    let per_second = match job.format {
        Format::Pcm { rate, .. } => rate as f64 * frame as f64,
        Format::Dop { rate } | Format::Dsd { rate } => rate as f64 / 8.0 * CHANNELS as f64,
    };
    let bytes = (per_second * job.secs) as u64;
    let unit = match job.format {
        Format::Dsd { .. } => frame * 4,
        _ => frame,
    };
    bytes - bytes % unit
}

struct Options {
    config: StreamConfig,
    /// Hardware volume of the jobs; the minimum when not given.
    volume: Option<f64>,
    starve: Option<(f64, u64)>,
    recover: Option<f64>,
}

fn print_report(job: &Job, report: &Report, hash: &str) {
    let c = &report.confirmation;
    let host_hz = report.frames as f64 / report.elapsed.as_secs_f64();
    println!(
        "RESULT format=\"{}\" file={} alt={} wire={:?} clock_set={} clock_read={} clock_read_back={} clock_valid={:?} active_alt={:?} feedback={:?} urb_ms={:.3} queue_ms={:.3} \
         elapsed_s={:.3} frames={} bytes={} urbs={} sha256={} \
         fb_mean_hz={:.3} fb_ppm={:.1} fb_min_hz={:.3} fb_max_hz={:.3} fb_accepted={} fb_rejected={} fb_shift={:?} host_hz={:.1} \
         packet_errors={} short_packets={} starved={} min_headroom_ms={:.2} underrun_frames={} clamped={} clean={}",
        c.format,
        job.file.display(),
        c.alt_setting,
        c.wire,
        c.clock_rate,
        c.clock_rate_read,
        c.clock_read_back,
        c.clock_valid,
        c.active_alt_setting,
        c.feedback,
        c.urb_duration.as_secs_f64() * 1e3,
        c.queue.as_secs_f64() * 1e3,
        report.elapsed.as_secs_f64(),
        report.frames,
        report.bytes,
        report.urbs,
        hash,
        report.feedback_mean_hz.unwrap_or(0.0),
        report.feedback_ppm().unwrap_or(f64::NAN),
        report.feedback_min_hz.unwrap_or(0.0),
        report.feedback_max_hz.unwrap_or(0.0),
        report.feedback_accepted,
        report.feedback_rejected,
        report.feedback_shift,
        host_hz,
        report.packet_errors,
        report.short_packets,
        report.starved,
        report.min_headroom_ms,
        report.underrun_frames,
        report.clamped,
        report.clean()
    );
    let _ = std::io::stdout().flush();
}

fn play_job(device: &mut UacDevice, job: &Job, options: &Options) -> Result<(), Error> {
    let mut data = fs::read(&job.file)
        .map_err(|e| Error::Unsupported(format!("{}: {e}", job.file.display())))?;
    let in_frame = input_frame(job.format);
    data.truncate(data.len() - data.len() % (in_frame * 4));
    if data.is_empty() {
        return Err(Error::Unsupported(format!(
            "{}: shorter than {} bytes",
            job.file.display(),
            in_frame * 4
        )));
    }
    device.select_path(job.format, CHANNELS as u8)?;
    let min_db = match device.volume_control() {
        Some(volume) if !volume.channels.is_empty() => volume
            .min_db()
            .ok_or_else(|| Error::Unsupported("hardware volume range unknown".into()))?,
        _ => {
            return Err(Error::Unsupported(
                "no hardware volume the bench can set".into(),
            ));
        }
    };
    let path = device.open_path(Some(options.volume.unwrap_or(min_db)), Some(false), false)?;
    println!(
        "PATH volume_db={:?} muted={:?} active={:?}",
        path.volume_db, path.muted, path.active
    );
    let outcome = (|| -> Result<(), Error> {
        let (stream_format, _) = device
            .capabilities()
            .select(job.format, CHANNELS as u8)
            .ok_or_else(|| Error::Unsupported(job.format.to_string()))?;
        let wire = stream_format.wire;
        let (packing, out_frame) = match (job.format, wire) {
            (
                Format::Pcm { bits, .. },
                WireFormat::Pcm {
                    subslot,
                    bits: wire_bits,
                    ..
                },
            ) => (
                Packing::Pcm {
                    in_width: (bits as usize).div_ceil(8) as u8,
                    subslot,
                    bits: wire_bits,
                },
                subslot as usize * CHANNELS,
            ),
            (Format::Dop { .. }, WireFormat::Dop { subslot }) => (
                Packing::Dop(DopPacker::new(CHANNELS, subslot)),
                subslot as usize * CHANNELS,
            ),
            (Format::Dsd { .. }, WireFormat::Dsd { word, bit_reversed }) => (
                Packing::Native(NativePacker::new(CHANNELS, word, bit_reversed)),
                word.bytes() * CHANNELS,
            ),
            _ => return Err(Error::Unsupported(format!("{wire:?} for {}", job.format))),
        };
        let in_frame = match &packing {
            Packing::Native(packer) => packer.input_frame_bytes(),
            Packing::Dop(packer) => packer.input_frame_bytes(),
            Packing::Pcm { .. } => in_frame,
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        let source = FileSource {
            data,
            position: 0,
            remaining: job_bytes(job),
            packing,
            in_frame,
            out_frame,
            hasher: Sha256::new(),
            report: sender,
            starve: options.starve.map(|(at, ms)| {
                (
                    Instant::now() + Duration::from_secs_f64(at),
                    Duration::from_millis(ms),
                )
            }),
        };
        info!(
            "job {} from {} for {} s",
            job.format,
            job.file.display(),
            job.secs
        );
        let stream = device.start(
            job.format,
            CHANNELS as u8,
            options.config.clone(),
            Box::new(source),
            None,
        )?;
        let outcome = stream.wait();
        let hash = receiver.recv().unwrap_or_default();
        match outcome {
            Ok(report) => {
                print_report(job, &report, &hash);
                Ok(())
            }
            Err(error) => {
                println!(
                    "FAILED format=\"{}\" error=\"{error}\" sha256={hash}",
                    job.format
                );
                Err(error)
            }
        }
    })();
    if let Err(error) = device.restore_path(&path) {
        println!("RESTORE error=\"{error}\"");
    }
    outcome
}

fn play(args: &[String]) -> Result<(), String> {
    let (vendor, product) = parse_id(args.first().ok_or("missing VID:PID")?)?;
    let mut options = Options {
        config: StreamConfig::default(),
        volume: None,
        starve: None,
        recover: None,
    };
    let mut jobs = Vec::new();
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        let mut value = || rest.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--latency" => {
                options.config.buffer = Buffer::Duration(Duration::from_millis(
                    value()?.parse().map_err(|e| format!("{e}"))?,
                ))
            }
            "--packets" => {
                options.config.packets = match value()?.as_str() {
                    "default" => Packets::Default,
                    "large" => Packets::Large,
                    "one" => Packets::One,
                    "two" => Packets::Two,
                    other => return Err(format!("--packets {other}")),
                }
            }
            "--starve" => {
                let text = value()?;
                let (at, ms) = text.split_once(':').ok_or("--starve SECS:MS")?;
                options.starve = Some((
                    at.parse().map_err(|e| format!("{e}"))?,
                    ms.parse().map_err(|e| format!("{e}"))?,
                ));
            }
            "--volume" => options.volume = Some(value()?.parse().map_err(|e| format!("{e}"))?),
            "--recover" => options.recover = Some(value()?.parse().map_err(|e| format!("{e}"))?),
            job => jobs.push(parse_job(job)?),
        }
    }
    let mut device = open(vendor, product)?;
    for job in &jobs {
        match play_job(&mut device, job, &options) {
            Ok(()) => {}
            Err(Error::DeviceLost) => {
                println!("LOSS format=\"{}\" error=\"device lost\"", job.format);
                drop(device);
                let Some(secs) = options.recover else {
                    return Err("device lost".into());
                };
                return recover(vendor, product, job, secs, &options);
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

/// Waits until the device can be opened again after a loss and plays the job
/// again. A deauthorized device keeps its node but has no interfaces to
/// claim, so the open itself is what tells that it is back.
fn recover(
    vendor: u16,
    product: u16,
    job: &Job,
    secs: f64,
    options: &Options,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(120);
    let started = Instant::now();
    let mut device = loop {
        if find_device(vendor, product).is_some() {
            std::thread::sleep(Duration::from_secs(2));
            match open(vendor, product) {
                Ok(device) => break device,
                Err(error) => info!("not back yet: {error}"),
            }
        }
        if Instant::now() > deadline {
            return Err("device did not come back".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    println!("BACK after_s={:.1}", started.elapsed().as_secs_f64());
    let job = Job {
        secs,
        ..job.clone()
    };
    let options = Options {
        config: options.config.clone(),
        volume: options.volume,
        starve: None,
        recover: None,
    };
    play_job(&mut device, &job, &options).map_err(|e| e.to_string())
}

fn info(args: &[String]) -> Result<(), String> {
    let (vendor, product) = parse_id(args.first().ok_or("missing VID:PID")?)?;
    let device = open(vendor, product)?;
    for format in device.capabilities().formats() {
        println!("FORMAT {format}");
    }
    if let Some(volume) = device.volume_control() {
        println!(
            "VOLUME unit={} channels={:?} min_db={:?} max_db={:?} step_db={:?} scale={:?} mute_channels={:?}",
            volume.unit,
            volume.channels,
            volume.min_db(),
            volume.max_db(),
            volume.step_db(),
            volume.scale,
            volume.mute_channels
        );
    }
    if let Some(dir) = args.get(1) {
        for (clock, raw) in device.clock_ranges_raw() {
            let path = Path::new(dir).join(format!("clock{clock}-range.bin"));
            fs::write(&path, raw).map_err(|e| format!("{}: {e}", path.display()))?;
            println!("FIXTURE {}", path.display());
        }
    }
    Ok(())
}

fn volume(args: &[String]) -> Result<(), String> {
    let (vendor, product) = parse_id(args.first().ok_or("missing VID:PID")?)?;
    let device = open(vendor, product)?;
    let e = |error: Error| error.to_string();
    let min_db = device
        .volume_control()
        .and_then(|volume| volume.min_db())
        .ok_or("no hardware volume range")?;
    let initial = device.volume_db().map_err(e)?;
    let initial_mute = device.mute().ok();
    println!("VOLUME initial_db={initial:.3} initial_mute={initial_mute:?}");
    device.set_volume_db(min_db).map_err(e)?;
    let outcome = (|| -> Result<(), String> {
        for arg in &args[1..] {
            let db: f64 = arg.parse().map_err(|e| format!("{arg}: {e}"))?;
            let read = device.set_volume_db(db).map_err(e)?;
            println!("VOLUME set_db={db:.3} read_db={read:.3}");
        }
        if initial_mute.is_some() {
            let on = device.set_mute(true).map_err(e)?;
            let off = device.set_mute(false).map_err(e)?;
            println!("MUTE set=true read={on} set=false read={off}");
        }
        Ok(())
    })();
    let restored = device
        .set_volume_db(min_db)
        .and_then(|_| device.set_volume_db(initial))
        .map_err(e);
    if let Some(mute) = initial_mute {
        device.set_mute(mute).map_err(e)?;
    }
    outcome?;
    println!(
        "VOLUME restored_db={:.3} mute={:?}",
        restored?,
        device.mute().ok()
    );
    Ok(())
}

/// Writes a stereo PCM test file: a 997 Hz tone at −6 dBFS on the left and
/// pseudo-random noise at −20 dBFS on the right, both with random low bits
/// so that every bit of every sample changes.
fn gen_pcm(args: &[String]) -> Result<(), String> {
    let [rate, bits, secs, out] = args else {
        return Err("gen-pcm RATE BITS SECS OUT".into());
    };
    let rate: u32 = rate.parse().map_err(|e| format!("{e}"))?;
    let bits: u32 = bits.parse().map_err(|e| format!("{e}"))?;
    let secs: f64 = secs.parse().map_err(|e| format!("{e}"))?;
    let width = bits.div_ceil(8) as usize;
    let frames = (rate as f64 * secs) as usize;
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15 ^ (rate as u64) << 8 ^ bits as u64;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut data = Vec::with_capacity(frames * width * CHANNELS);
    for frame in 0..frames {
        let phase = 2.0 * std::f64::consts::PI * 997.0 * frame as f64 / rate as f64;
        let left = (phase.sin() * 0.5 * i32::MAX as f64) as i32 ^ (random() as i32 & 0xFF);
        let right = ((random() as i32) / 10) ^ (random() as i32 & 0xFF);
        for sample in [left, right] {
            data.extend_from_slice(&sample.to_le_bytes()[4 - width..]);
        }
    }
    fs::write(out, &data).map_err(|e| format!("{out}: {e}"))?;
    println!("GEN {out} frames={frames} bytes={}", data.len());
    Ok(())
}

fn main() -> ExitCode {
    init_logging();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("info") => info(&args[1..]),
        Some("play") => play(&args[1..]),
        Some("volume") => volume(&args[1..]),
        Some("gen-pcm") => gen_pcm(&args[1..]),
        _ => Err("usage: uac-bench info|play|volume|gen-pcm ...".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            error!("{message}");
            ExitCode::FAILURE
        }
    }
}
