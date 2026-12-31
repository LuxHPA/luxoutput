// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! `AudioTrack` driver. `AudioTrack` is a Java API, so the application
//! creates the track on behalf of the library, which feeds it through JNI
//! from a writer thread. On USB devices it can request the bit-perfect mixer
//! behavior of Android 14 and newer; the direct strategies of
//! [`super::direct`] build their tracks here too, and the native track of
//! [`super::builtin_dac`] plays through the same stream.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::{Driver, Granted, Opened, PathCertainty, PlayRequest, Stream, StreamPoll};
use crate::android::platform::{
    AudioRoutes, CHANNEL_OUT_STEREO, DirectProbe, MIXER_BEHAVIOR_BIT_PERFECT, MixerAttributes,
    Platform, Track, TrackMemory, TrackRequest, TrackStatus,
};
use crate::android::sink::Feed;
use crate::android::verify::{self, Certainty, RouteFinding};
use crate::android::{lock, names};
use crate::stream::Shared;

/// Bytes written per call, about 20 ms at 192 kHz 32-bit stereo.
const WRITE_BYTES: usize = 32 * 1024;
/// Pause before writing again into a full track.
const WRITE_RETRY: Duration = Duration::from_millis(5);
/// Audio a live track keeps queued with silence while the player writes
/// nothing: four pauses of the writer.
const SILENCE_MARGIN_MS: u64 = 20;
/// Time without audio from the player after which a track that has not
/// started yet is filled with silence: a direct track starts only when full.
const START_STALL: Duration = Duration::from_millis(50);
/// Buffer of a mixed track, in multiples of the minimum buffer.
const MIXER_BUFFER_MULTIPLIER: i32 = 4;

/// How a track asks for its output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrackMode {
    /// Media attributes, through the mixer unless Android decides otherwise.
    Mixer,
    /// The bit-perfect mixer attributes of Android 14 and newer, set first.
    BitPerfect,
    /// One of the direct strategies.
    Direct(super::direct::TrackStrategy),
}

/// Opens a track in `mode`. The bit-perfect mixer attributes, when set,
/// stay set while the track plays and are cleared if it does not open.
pub(crate) fn open(request: &PlayRequest, mode: TrackMode) -> Result<Opened, String> {
    if mode != TrackMode::BitPerfect {
        return open_track(request, mode, None);
    }
    let opened = set_mixer(request).and_then(|mixer| open_track(request, mode, Some(mixer)));
    if opened.is_err() {
        request.platform.clear_mixer(request.device.id);
    }
    opened
}

fn open_track(
    request: &PlayRequest,
    mode: TrackMode,
    mixer: Option<MixerAttributes>,
) -> Result<Opened, String> {
    let platform = request.platform;
    let device_id = request.device.id;
    let formats = match (&mixer, mode) {
        (Some(mixer), _) => vec![
            names::format_of_encoding(mixer.encoding)
                .ok_or("the bit-perfect mixer encoding is not PCM")?,
        ],
        (None, mode) => {
            let driver = match mode {
                TrackMode::Direct(_) => Driver::DirectTrackOffload,
                TrackMode::Mixer | TrackMode::BitPerfect => Driver::AudioTrack,
            };
            let formats = driver.sample_formats(request.system.sdk_int);
            request.carriers(|format| formats.contains(&format))
        }
    };
    let strategy = match mode {
        TrackMode::Direct(strategy) => Some(strategy),
        TrackMode::Mixer | TrackMode::BitPerfect => None,
    };
    let mut failures = Vec::new();
    for format in formats {
        let encoding = names::encoding_of(format);
        let frame_bytes = format.bytes() * request.channels as usize;
        let hw_av_sync = strategy == Some(super::direct::TrackStrategy::HwAvSync);
        let minimum = platform.min_buffer_size(request.sample_rate, CHANNEL_OUT_STEREO, encoding);
        if minimum <= 0 {
            let error = format!(
                "getMinBufferSize({} Hz, {}) = {}",
                request.sample_rate,
                names::encoding(encoding),
                names::track_error(minimum)
            );
            log::warn!("AudioTrack refused {}: {error}", format.name());
            failures.push(format!("{}: {error}", format.name()));
            continue;
        }
        let buffer_bytes = match strategy {
            Some(_) => {
                super::direct::buffer_bytes(hw_av_sync, minimum, request.sample_rate, frame_bytes)
            }
            None => minimum * MIXER_BUFFER_MULTIPLIER,
        };
        log::info!(
            "AudioTrack request: device {device_id}, {} Hz, {}, stereo, usage media, content music, attribute flags {}, performance mode none, buffer {buffer_bytes} bytes ({} frames, minimum {minimum} bytes)",
            request.sample_rate,
            names::encoding(encoding),
            if hw_av_sync {
                "FLAG_HW_AV_SYNC"
            } else {
                "none"
            },
            buffer_bytes / frame_bytes as i32
        );
        let track_request = TrackRequest {
            device_id,
            sample_rate: request.sample_rate,
            encoding,
            channel_mask: CHANNEL_OUT_STEREO,
            buffer_bytes,
            hw_av_sync,
        };
        let routes_before = strategy.and_then(|_| super::direct::read_routes(platform.as_ref()));
        let track = match platform.open_track(&track_request) {
            Ok(track) => track,
            Err(error) => {
                log::warn!("AudioTrack refused {}: {error}", format.name());
                failures.push(format!("{}: {error}", format.name()));
                continue;
            }
        };
        return stream(Setup {
            platform: platform.clone(),
            track: Arc::from(track),
            device_id,
            source_rate: request.sample_rate,
            source_format: request.source_format(),
            sent_as: format.name().to_owned(),
            frame_bytes,
            buffer_bytes,
            timed: hw_av_sync,
            mixer,
            direct: strategy.is_some(),
            routes_before,
        });
    }
    Err(format!(
        "AudioTrack refused every format: {}",
        failures.join("; ")
    ))
}

/// A track that opened, and what its stream plays.
pub(super) struct Setup {
    pub(crate) platform: Arc<dyn Platform>,
    pub(crate) track: Arc<dyn Track>,
    pub(crate) device_id: i32,
    /// Frames per second of the feed.
    pub(crate) source_rate: u32,
    pub(crate) source_format: String,
    /// The format the track takes, as the stream reports it.
    pub(crate) sent_as: String,
    /// Bytes of a frame of the feed.
    pub(crate) frame_bytes: usize,
    pub(crate) buffer_bytes: i32,
    /// Writes carry presentation timestamps (HW A/V sync).
    pub(crate) timed: bool,
    pub(crate) mixer: Option<MixerAttributes>,
    /// The track asks for a direct output: the stream probes it and reads
    /// the routes.
    pub(crate) direct: bool,
    /// Audio routes read just before the track was created.
    pub(crate) routes_before: Option<AudioRoutes>,
}

/// The stream of a track that opened.
pub(super) fn stream(setup: Setup) -> Result<Opened, String> {
    let track = setup.track;
    let probe = setup.direct.then(|| match track.probe_direct() {
        Ok(probe) => {
            log::info!("AudioTrack direct probe: {probe:?}");
            Some(probe)
        }
        Err(error) => {
            log::warn!("AudioTrack direct probe failed: {error}");
            None
        }
    });
    let status = track.status()?;
    let stream = TrackStream {
        platform: setup.platform,
        track,
        device_id: setup.device_id,
        source_rate: setup.source_rate,
        source_format: setup.source_format,
        sent_as: setup.sent_as,
        frame_bytes: setup.frame_bytes,
        ring: None,
        buffer_bytes: setup.buffer_bytes,
        timed: setup.timed,
        probe: probe.flatten(),
        mixer: setup.mixer,
        direct: setup.direct,
        routes_before: setup.routes_before,
        route: Mutex::new(RouteFinding::Unread(
            "the audio patches are read once the track plays".to_owned(),
        )),
        route_read: false,
        status: Mutex::new(status),
        path_certainty: PathCertainty::default(),
        writer: None,
        stop: Arc::new(AtomicBool::new(false)),
        writer_result: Arc::new(Mutex::new(None)),
        max_head: 0,
        head_wraps: 0,
        last_head: 0,
    };
    let granted = stream.granted();
    Ok(Opened {
        stream: Box::new(stream),
        granted,
    })
}

/// Writes the audio of `live` into the track until `stop`. The track
/// plays once the first write has primed it; from then on, when the player
/// has written nothing and the track is about to run dry, silence keeps
/// [`SILENCE_MARGIN_MS`] queued in it, and `live` counts it. A track that has
/// not started when the player stops writing for [`START_STALL`] is filled
/// with silence, so that a direct track starts and plays out what it holds.
fn write_live(
    track: &dyn Track,
    live: &mut Feed,
    stop: &AtomicBool,
    chunk: usize,
    rate: u64,
    timed: bool,
) -> Result<(), String> {
    let mut frames_written: u64 = 0;
    let mut playing = false;
    let frame_bytes = live.frame_bytes();
    let margin = rate * SILENCE_MARGIN_MS / 1000;
    let mut last_audio = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let timestamp = timed.then(|| (frames_written * 1_000_000_000 / rate) as i64);
        let Some((offset, length)) = live.readable(chunk) else {
            if playing {
                let status = track.status()?;
                // The head position is a 32-bit frame counter that wraps.
                let queued =
                    u64::from((frames_written as u32).wrapping_sub(status.head_position as u32));
                let target = if status.head_position == 0 && last_audio.elapsed() >= START_STALL {
                    u64::try_from(status.buffer_frames).unwrap_or(0)
                } else {
                    margin
                };
                if queued < target {
                    let (offset, length) = live.silent((target - queued) as usize * frame_bytes);
                    let bytes = track
                        .write_silence(offset, length, timestamp)
                        .map_err(|error| format!("write failed: {error}"))?;
                    live.pad((bytes / frame_bytes) as u64);
                    frames_written += (bytes / frame_bytes) as u64;
                    if bytes > 0 {
                        continue;
                    }
                }
            }
            thread::sleep(WRITE_RETRY);
            continue;
        };
        match track.write(offset, length, timestamp) {
            Ok(0) => thread::sleep(WRITE_RETRY),
            Ok(bytes) => {
                live.consume(bytes);
                frames_written += (bytes / frame_bytes) as u64;
                last_audio = Instant::now();
            }
            Err(error) => return Err(format!("write failed: {error}")),
        }
        if !playing {
            track
                .play()
                .map_err(|error| format!("play failed: {error}"))?;
            playing = true;
        }
    }
    Ok(())
}

/// Sets the bit-perfect mixer attributes, or fails when Android refuses
/// them or reads back others.
fn set_mixer(request: &PlayRequest) -> Result<MixerAttributes, String> {
    let offered = request
        .device
        .mixer_attributes
        .as_deref()
        .unwrap_or_default();
    let candidates: Vec<&MixerAttributes> = offered
        .iter()
        .filter(|mixer| {
            mixer.behavior == MIXER_BEHAVIOR_BIT_PERFECT
                && mixer.sample_rate == request.sample_rate
                && mixer.channel_mask == CHANNEL_OUT_STEREO
        })
        .collect();
    let attributes = request
        .carriers(|_| true)
        .into_iter()
        .find_map(|format| {
            candidates
                .iter()
                .find(|mixer| names::format_of_encoding(mixer.encoding) == Some(format))
        })
        .map(|mixer| (*mixer).clone())
        .ok_or_else(|| {
            format!(
                "the device has no bit-perfect stereo mixer for {}",
                request.source_format()
            )
        })?;
    let accepted = request
        .platform
        .set_bit_perfect_mixer(request.device.id, &attributes)?;
    let readback = request.platform.preferred_mixer(request.device.id)?;
    log::info!(
        "bit-perfect mixer on device {}: requested {attributes:?}, accepted {accepted}, read back {readback:?}",
        request.device.id
    );
    if !accepted {
        return Err("Android refused the bit-perfect mixer attributes".to_owned());
    }
    if readback.as_ref() != Some(&attributes) {
        return Err("the preferred mixer attributes read back differ from the ones set".to_owned());
    }
    Ok(attributes)
}

struct TrackStream {
    platform: Arc<dyn Platform>,
    track: Arc<dyn Track>,
    device_id: i32,
    source_rate: u32,
    source_format: String,
    sent_as: String,
    frame_bytes: usize,
    /// The ring the writer reads the audio from, once it started.
    ring: Option<Arc<Shared>>,
    buffer_bytes: i32,
    /// Writes carry presentation timestamps (HW A/V sync).
    timed: bool,
    probe: Option<DirectProbe>,
    mixer: Option<MixerAttributes>,
    /// The track asks for a direct output.
    direct: bool,
    /// Audio routes read just before the track was created.
    routes_before: Option<AudioRoutes>,
    route: Mutex<RouteFinding>,
    /// The routes have been read while playing.
    route_read: bool,
    status: Mutex<TrackStatus>,
    /// The certainty of the path, decided again when the format or the
    /// routing of the track changes.
    path_certainty: PathCertainty<(u32, i32, u32, Option<i32>, bool)>,
    writer: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    /// Set by the writer when it ends: `Ok` after the last byte, or the error.
    writer_result: Arc<Mutex<Option<Result<(), String>>>>,
    max_head: u64,
    /// Times the 32-bit playback head has wrapped, and its last value.
    head_wraps: u64,
    last_head: u64,
}

impl TrackStream {
    /// The evidence about the path of the track, before the gaps of the
    /// stream.
    fn path_evidence(&self, status: &TrackStatus, route: &RouteFinding) -> verify::Evidence {
        match &self.mixer {
            Some(mixer) => verify::bit_perfect_mixer(mixer, status, self.device_id),
            None if self.direct => {
                verify::direct_track(self.probe.as_ref(), status, self.source_rate, route)
            }
            None => verify::mixed_track(),
        }
    }

    /// The underruns of the track and the silence the ring played.
    fn gaps(&self, status: &TrackStatus) -> verify::Gaps {
        verify::Gaps::android(
            status.underruns.max(0) as u64,
            self.ring.as_ref().map_or(0, |ring| ring.status().silence),
        )
    }
}

impl Stream for TrackStream {
    fn start(&mut self, mut feed: Feed) -> Result<(), String> {
        self.track.attach(TrackMemory::of(&feed))?;
        self.ring = Some(feed.shared().clone());
        let track = self.track.clone();
        let stop = self.stop.clone();
        let result = self.writer_result.clone();
        let frame_bytes = self.frame_bytes;
        let chunk = WRITE_BYTES / frame_bytes * frame_bytes;
        let rate = u64::from(self.source_rate);
        let timed = self.timed;
        let writer = thread::Builder::new()
            .name("luxdroid-track".to_owned())
            .spawn(move || {
                let outcome = write_live(track.as_ref(), &mut feed, &stop, chunk, rate, timed);
                *lock(&result) = Some(outcome);
            })
            .map_err(|error| format!("AudioTrack writer not started: {error}"))?;
        self.writer = Some(writer);
        Ok(())
    }

    fn poll(&mut self) -> StreamPoll {
        let mut poll = StreamPoll::default();
        match self.track.status() {
            Ok(status) => {
                let head = status.head_position.max(0) as u64;
                if head + (1 << 31) < self.last_head {
                    self.head_wraps += 1;
                }
                self.last_head = head;
                self.max_head = self.max_head.max((self.head_wraps << 32) + head);
                *lock(&self.status) = status;
            }
            Err(error) => poll.failure = Some(error),
        }
        if self.direct && !self.route_read && self.max_head > 0 {
            self.route_read = true;
            let routed = lock(&self.status).routed_device_id;
            let after = super::direct::read_routes(self.platform.as_ref());
            let finding = verify::route(self.routes_before.as_ref(), after.as_ref(), routed);
            log::info!("audio routes while playing: {}", finding.text());
            *lock(&self.route) = finding;
        }
        if let Some(Err(error)) = &*lock(&self.writer_result) {
            poll.failure = Some(format!("AudioTrack {error}"));
        }
        poll.frames_played = self.max_head;
        poll
    }

    fn granted(&self) -> Granted {
        let status = lock(&self.status).clone();
        let mut facts = vec![
            ("Source".to_owned(), self.source_format.clone()),
            ("Sent as".to_owned(), self.sent_as.clone()),
            (
                "Track sample rate".to_owned(),
                format!("{} Hz", status.sample_rate),
            ),
            (
                "Track playback rate".to_owned(),
                format!("{} Hz", status.playback_rate),
            ),
            (
                "Track encoding".to_owned(),
                names::encoding(status.encoding),
            ),
            (
                "Track channels".to_owned(),
                status.channel_count.to_string(),
            ),
            (
                "Performance mode".to_owned(),
                names::track_performance_mode(status.performance_mode),
            ),
            (
                "Buffer".to_owned(),
                format!(
                    "{} frames (requested {} bytes)",
                    status.buffer_frames, self.buffer_bytes
                ),
            ),
            ("Requested device".to_owned(), self.device_id.to_string()),
            (
                "Routed device".to_owned(),
                status
                    .routed_device_id
                    .map_or_else(|| "not known yet".to_owned(), |id| id.to_string()),
            ),
        ];
        if self.direct {
            facts.push((
                "Direct probe".to_owned(),
                match &self.probe {
                    Some(probe) => format!(
                        "setPlaybackRate(rate - 1) = {}, rate restored: {}",
                        probe.result,
                        if probe.restored { "yes" } else { "no" }
                    ),
                    None => "did not run".to_owned(),
                },
            ));
        }
        if let Some(probe) = &self.probe {
            facts.extend(
                probe
                    .attribute_flags
                    .map(|flags| ("Attribute flags".to_owned(), names::attribute_flags(flags))),
            );
            facts.extend(
                probe
                    .output_flags
                    .map(|flags| ("Client output flags".to_owned(), names::output_flags(flags))),
            );
        }
        let route = lock(&self.route).clone();
        if self.direct {
            facts.push(("Audio routes".to_owned(), route.text()));
        }
        if let Some(mixer) = &self.mixer {
            facts.push((
                "Bit-perfect mixer".to_owned(),
                format!(
                    "{} Hz, {}; accepted and read back",
                    mixer.sample_rate,
                    names::encoding(mixer.encoding),
                ),
            ));
        }
        let evidence = self
            .path_evidence(&status, &route)
            .with_gaps(self.gaps(&status));
        Granted { facts, evidence }
    }

    fn certainty(&mut self) -> Certainty {
        let status = lock(&self.status).clone();
        // The path changes with the format and the routing of the track,
        // and once the routes are read while playing.
        let key = (
            status.sample_rate,
            status.encoding,
            status.channel_count,
            status.routed_device_id,
            self.route_read,
        );
        let mut path = std::mem::take(&mut self.path_certainty);
        let certainty = path.get(key, || {
            self.path_evidence(&status, &lock(&self.route)).certainty
        });
        self.path_certainty = path;
        self.gaps(&status).certainty(certainty)
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.track.halt();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        if self.mixer.is_some() {
            self.platform.clear_mixer(self.device_id);
            log::info!("bit-perfect mixer cleared on device {}", self.device_id);
        }
    }
}

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::*;
    use crate::format::{DOP_MARKERS, DsdFormat, Representation};

    /// The DoP stream of the test: 24-bit samples, whose last byte is the marker.
    const DOP: Representation = Representation::Dsd(DsdFormat::DopPacked24Le);
    const FRAME_BYTES: usize = 6;
    const FRAMES: usize = 20_000;

    /// A track that plays at once what it takes, an odd number of frames at a time, until it
    /// has taken [`FRAMES`].
    struct Recorder<'a> {
        memory: TrackMemory,
        taken: Mutex<Vec<u8>>,
        stop: &'a AtomicBool,
    }

    impl Recorder<'_> {
        fn take(
            &self,
            (data, size): (*mut u8, usize),
            offset: usize,
            length: usize,
        ) -> Result<usize, String> {
            let length = length.min(501 * FRAME_BYTES);
            assert!(offset + length <= size);
            let mut taken = lock(&self.taken);
            // SAFETY: within the memory of the feed, which nothing writes meanwhile.
            taken.extend(unsafe { std::slice::from_raw_parts(data.add(offset), length) });
            if taken.len() >= FRAMES * FRAME_BYTES {
                self.stop.store(true, Ordering::Release);
            }
            Ok(length)
        }
    }

    impl Track for Recorder<'_> {
        fn probe_direct(&self) -> Result<DirectProbe, String> {
            Err("no probe".to_owned())
        }

        fn attach(&self, _memory: TrackMemory) -> Result<(), String> {
            Ok(())
        }

        fn play(&self) -> Result<(), String> {
            Ok(())
        }

        fn write(&self, offset: usize, length: usize, _: Option<i64>) -> Result<usize, String> {
            self.take(self.memory.ring(), offset, length)
        }

        fn write_silence(
            &self,
            offset: usize,
            length: usize,
            _: Option<i64>,
        ) -> Result<usize, String> {
            self.take(self.memory.silence(), offset, length)
        }

        fn halt(&self) {}

        fn status(&self) -> Result<TrackStatus, String> {
            Ok(TrackStatus {
                sample_rate: 176_400,
                playback_rate: 176_400,
                encoding: 0,
                channel_count: 2,
                performance_mode: 0,
                routed_device_id: None,
                underruns: 0,
                head_position: (lock(&self.taken).len() / FRAME_BYTES) as i64,
                buffer_frames: 0,
            })
        }
    }

    #[test]
    fn silence_continues_the_dop_markers() {
        let shared = Shared::new(DOP, 64).unwrap();
        // One frame of audio: the silence after it starts from the other marker.
        let mut frame = [0; FRAME_BYTES];
        DOP.silence(&mut frame, DOP_MARKERS[0]);
        shared.write(&frame);
        let mut feed = Feed::new(shared, DOP, Arc::default());
        let stop = AtomicBool::new(false);
        let track = Recorder {
            memory: TrackMemory::of(&feed),
            taken: Mutex::default(),
            stop: &stop,
        };
        write_live(&track, &mut feed, &stop, WRITE_BYTES, 176_400, false).unwrap();
        let taken = lock(&track.taken);
        for (n, frame) in taken.as_chunks::<FRAME_BYTES>().0.iter().enumerate() {
            let marker = DOP_MARKERS[n % 2];
            assert_eq!([frame[2], frame[5]], [marker; 2], "frame {n}");
        }
    }
}
