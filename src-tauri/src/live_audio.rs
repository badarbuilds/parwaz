//! Windows live-mode audio for Parwaz 0.1.3 (Lane B): microphone capture
//! and agent-voice playback over WASAPI via `cpal`, full duplex.
//!
//! Wire format (the brain's live contract, inferred from the brain and the
//! mac client — there is no LIVE-CONTRACT.md in the tree):
//! - Mic -> brain: PCM16 little-endian, mono, 24 kHz
//!   (`brain/src/freefall/live/agent.py` `feed_audio`: "Client mic PCM16
//!   24 kHz"; `crates/core/src/media.rs` `MediaKind::AudioIn`). Emitted in
//!   fixed 40 ms chunks (960 samples / 1920 bytes), the mac client's
//!   `PCMChunker` default (`base/app/.../Audio.swift`, chunks are 20-40 ms).
//! - Brain -> speaker: PCM16LE, mono, 24 kHz (`OUT_RATE = 24_000` in
//!   `agent.py`; `MediaKind::VoiceOut`; mac `VoicePlayer`).
//! The brain resamples per provider (Gemini/Qwen 16 kHz, OpenAI 24 kHz), so
//! the client always speaks 24 kHz both ways and never needs to know the
//! provider.
//!
//! Devices are opened at their native WASAPI shared-mode format (usually
//! 44.1/48 kHz float) and converted here: channels are averaged to mono and
//! the rate is converted with a streaming box-average (down) / linear (up)
//! resampler. Asking WASAPI for 24 kHz mono directly is less reliable than
//! converting, and the brain's own resampler is linear too, so this matches
//! house quality. No echo cancellation is available in WASAPI shared mode:
//! on speakers the agent's voice reaches the mic (the brain still does its
//! own VAD/barge-in server-side; local barge-in below is a latency shortcut
//! with a conservative threshold, and can be disabled).
//!
//! Nothing is written to disk. Audio lives in bounded in-memory queues and
//! is dropped, never spooled, when a consumer falls behind.
//!
//! Non-Windows builds compile the same API as a stub returning
//! [`LiveAudioError::Unsupported`], so Linux dev builds and unit tests of
//! the pure DSP below keep working; `cpal` is a Windows-only dependency.
//!
//! Coordinator wiring (lib.rs is owned by the coordinator, not this lane):
//!
//! ```ignore
//! mod live_audio;
//! use live_audio::{LiveAudio, LiveAudioConfig, LiveAudioEvent};
//! use std::sync::{Arc, Mutex};
//!
//! // In Tauri state: Mutex<LiveAudio>. On live.start:
//! let sink = Arc::new(move |ev: LiveAudioEvent| match ev {
//!     LiveAudioEvent::MicChunk(pcm) => { /* media frame AudioIn -> brain */ }
//!     LiveAudioEvent::MicLevel(level) => { /* emit parwaz://live-level */ }
//!     LiveAudioEvent::BargeIn => { /* tell brain/UI playback was cut */ }
//!     LiveAudioEvent::StreamError(e) => { /* log + surface, stop live */ }
//!     _ => {}
//! });
//! audio.lock().unwrap().start(LiveAudioConfig::default(), sink)?;
//! // On MediaKind::VoiceOut frames from the brain:
//! audio.lock().unwrap().play_pcm(&pcm)?;
//! // On live.stop / live.activity interrupted=true:
//! audio.lock().unwrap().interrupt_playback();
//! audio.lock().unwrap().stop();
//! ```

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Sample rate of the live wire format, both directions.
pub const LIVE_SAMPLE_RATE: u32 = 24_000;
/// Channels of the live wire format (mono).
pub const LIVE_CHANNELS: u16 = 1;
/// Default mic chunk length; the mac client allows 20-40 ms.
pub const DEFAULT_CHUNK_MS: u32 = 40;
/// Playback queue cap. The brain streams ahead of real time, but a stuck
/// consumer must not grow memory without bound; excess is dropped.
pub const MAX_PLAYBACK_MS: u32 = 60_000;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Why a live-audio operation failed. `kind()` gives a stable string for the
/// UI (matching the existing voice.ts error vocabulary where it overlaps).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveAudioError {
    /// No microphone exists (or the default input vanished).
    NoInputDevice,
    /// No speaker/headphone output exists.
    NoOutputDevice,
    /// Windows refused mic access (Settings > Privacy > Microphone, or the
    /// device is held exclusively). The string is the backend detail.
    PermissionDenied(String),
    /// A device id saved in settings no longer exists. `start` falls back
    /// to the default device and reports this via
    /// [`LiveAudioEvent::DeviceFallback`] instead of failing; the variant is
    /// for callers that resolve devices themselves.
    DeviceNotFound(String),
    /// The device is in exclusive use by another app.
    DeviceBusy(String),
    /// This platform/build has no live audio (non-Windows stub), or the
    /// device only offers a sample format we do not convert.
    Unsupported(String),
    /// Backend stream failure (device unplugged mid-session, WASAPI error).
    Stream(String),
    /// `start` called while already running.
    AlreadyRunning,
    /// Playback/interrupt called while stopped.
    NotRunning,
}

impl LiveAudioError {
    /// Stable machine-readable kind for UI/logs: "no-mic", "no-speaker",
    /// "permission", "device-not-found", "device-busy", "unsupported",
    /// "stream", "already-running", "not-running".
    pub fn kind(&self) -> &'static str {
        match self {
            LiveAudioError::NoInputDevice => "no-mic",
            LiveAudioError::NoOutputDevice => "no-speaker",
            LiveAudioError::PermissionDenied(_) => "permission",
            LiveAudioError::DeviceNotFound(_) => "device-not-found",
            LiveAudioError::DeviceBusy(_) => "device-busy",
            LiveAudioError::Unsupported(_) => "unsupported",
            LiveAudioError::Stream(_) => "stream",
            LiveAudioError::AlreadyRunning => "already-running",
            LiveAudioError::NotRunning => "not-running",
        }
    }
}

impl fmt::Display for LiveAudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LiveAudioError::NoInputDevice => {
                write!(f, "No microphone was found. Connect one, or type instead.")
            }
            LiveAudioError::NoOutputDevice => {
                write!(f, "No speaker or headphones were found.")
            }
            LiveAudioError::PermissionDenied(d) => write!(
                f,
                "Microphone permission was refused. Allow the mic for Parwaz in Windows Settings > Privacy > Microphone. ({d})"
            ),
            LiveAudioError::DeviceNotFound(id) => {
                write!(f, "The saved audio device is no longer available: {id}")
            }
            LiveAudioError::DeviceBusy(d) => {
                write!(f, "The audio device is in use by another app. ({d})")
            }
            LiveAudioError::Unsupported(d) => write!(f, "Live audio is not supported here: {d}"),
            LiveAudioError::Stream(d) => write!(f, "The audio stream failed: {d}"),
            LiveAudioError::AlreadyRunning => write!(f, "Live audio is already running."),
            LiveAudioError::NotRunning => write!(f, "Live audio is not running."),
        }
    }
}

impl std::error::Error for LiveAudioError {}

pub type Result<T> = std::result::Result<T, LiveAudioError>;

// ---------------------------------------------------------------------------
// Devices & configuration
// ---------------------------------------------------------------------------

/// One selectable input or output device. `id` is the stable backend id
/// (cpal `DeviceId` string, e.g. `wasapi:{...}`) — persist that in
/// settings, not the name; names collide and get renamed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Local barge-in: while agent audio is playing, sustained mic energy above
/// `threshold_rms` cuts playback immediately (and emits
/// [`LiveAudioEvent::BargeIn`]) instead of waiting for the brain's
/// server-side interruption. Mic chunks keep flowing to the brain either
/// way — this only flushes the local speaker queue.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BargeInConfig {
    pub enabled: bool,
    /// RMS over full scale (0.0-1.0) a mic chunk must reach. The brain's
    /// own `voiced()` check uses 0.01; locally we must also stay above
    /// speaker echo, so the default is deliberately higher. Headphone
    /// users can lower it; speaker users who get false cuts can raise it
    /// or disable local barge-in (the brain still interrupts).
    pub threshold_rms: f32,
    /// Consecutive loud chunks required before cutting (40 ms each by
    /// default, so 3 = 120 ms of speech). Rejects clicks and coughs.
    pub consecutive_chunks: u32,
    /// Ignore barge-in this long after playback (re)starts, so the agent's
    /// own onset transient through the speakers cannot cut itself off.
    pub grace_ms: u32,
}

impl Default for BargeInConfig {
    fn default() -> Self {
        BargeInConfig {
            enabled: true,
            threshold_rms: 0.035,
            consecutive_chunks: 3,
            grace_ms: 100,
        }
    }
}

/// How to open live audio. `None` device = Windows default at start time.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveAudioConfig {
    pub input_device_id: Option<String>,
    pub output_device_id: Option<String>,
    /// Mic chunk length, clamped to the mac client's 20-40 ms.
    pub chunk_ms: u32,
    pub barge_in: BargeInConfig,
}

impl Default for LiveAudioConfig {
    fn default() -> Self {
        LiveAudioConfig {
            input_device_id: None,
            output_device_id: None,
            chunk_ms: DEFAULT_CHUNK_MS,
            barge_in: BargeInConfig::default(),
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
impl LiveAudioConfig {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn chunk_samples(&self) -> usize {
        (LIVE_SAMPLE_RATE as usize * self.chunk_ms.clamp(20, 40) as usize) / 1000
    }
}

/// Events delivered to the sink passed to [`LiveAudio::start`].
///
/// The sink is called from the WASAPI capture thread: it must not block
/// (forward to a channel / the session thread and return). Panicking in the
/// sink will poison the capture thread — don't.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveAudioEvent {
    /// One mic chunk: PCM16LE mono 24 kHz, `chunk_ms` long (the final chunk
    /// flushed by `stop` may be shorter). Forward as a media `AudioIn`
    /// frame. Chunks flow continuously, silence included — the live
    /// backends expect an unbroken stream.
    MicChunk(Vec<u8>),
    /// Mic level 0.0-1.0 for the listening rings, once per chunk. Same
    /// mapping as the mac client: RMS dBFS -50..0 mapped linearly.
    MicLevel(f32),
    /// Agent-voice level 0.0-1.0 of the chunk just queued by `play_pcm`.
    PlaybackLevel(f32),
    /// Local barge-in fired: playback was cut because the user started
    /// talking over the agent. Fires once per playback episode.
    BargeIn,
    /// A saved device id no longer exists; the default device was opened
    /// instead so the session could still start.
    DeviceFallback { requested: String, used: String },
    /// The stream died mid-session (device unplugged, WASAPI failure).
    /// Live audio should be stopped and restarted by the caller.
    StreamError(LiveAudioError),
}

/// Event sink for [`LiveAudio::start`]. See [`LiveAudioEvent`] for the
/// threading contract.
pub type LiveAudioSink = Arc<dyn Fn(LiveAudioEvent) + Send + Sync>;

// ---------------------------------------------------------------------------
// Pure DSP (platform-independent, unit-tested on Linux)
// ---------------------------------------------------------------------------

/// Streaming mono resampler with phase carry across calls.
///
/// Downsampling box-averages the input span each output sample covers
/// (cheap anti-aliasing; plain linear picking aliases hiss at 48->24 kHz).
/// Upsampling linearly interpolates. Speech-grade, matching the brain's
/// linear `resample_pcm16`.
#[derive(Debug, Clone)]
#[cfg_attr(not(windows), allow(dead_code))]
struct Resampler {
    /// Input samples consumed per output sample.
    step: f64,
    /// Fractional read position within `carry`.
    pos: f64,
    /// Input samples not yet fully consumed (a few at most).
    carry: Vec<f32>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Resampler {
    fn new(from_rate: u32, to_rate: u32) -> Self {
        Resampler {
            step: from_rate as f64 / to_rate.max(1) as f64,
            pos: 0.0,
            carry: Vec::new(),
        }
    }

    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if (self.step - 1.0).abs() < f64::EPSILON {
            out.extend_from_slice(input);
            return;
        }
        self.carry.extend_from_slice(input);
        let n = self.carry.len();
        while self.pos + self.step <= n as f64 {
            let start = self.pos;
            let end = self.pos + self.step;
            let sample = if self.step > 1.0 {
                // Box average over [start, end), weighting partial samples.
                let mut sum = 0.0f64;
                let mut i = start.floor() as usize;
                while (i as f64) < end {
                    let lo = start.max(i as f64);
                    let hi = end.min(i as f64 + 1.0);
                    if hi > lo {
                        sum += self.carry[i] as f64 * (hi - lo);
                    }
                    i += 1;
                }
                (sum / self.step) as f32
            } else {
                let i = start.floor() as usize;
                let frac = (start - i as f64) as f32;
                let a = self.carry[i];
                let b = self.carry.get(i + 1).copied().unwrap_or(a);
                a + (b - a) * frac
            };
            out.push(sample);
            self.pos = end;
        }
        let consumed = self.pos.floor() as usize;
        if consumed > 0 {
            self.carry.drain(..consumed);
            self.pos -= consumed as f64;
        }
    }
}

/// Collects 24 kHz mono samples and emits fixed-size PCM16LE chunks,
/// mirroring the mac `PCMChunker`.
#[derive(Debug, Clone)]
#[cfg_attr(not(windows), allow(dead_code))]
struct Chunker {
    samples_per_chunk: usize,
    pending: Vec<i16>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Chunker {
    fn new(samples_per_chunk: usize) -> Self {
        Chunker {
            samples_per_chunk: samples_per_chunk.max(1),
            pending: Vec::new(),
        }
    }

    fn push(&mut self, samples: &[i16]) -> Vec<Vec<u8>> {
        self.pending.extend_from_slice(samples);
        let mut out = Vec::new();
        while self.pending.len() >= self.samples_per_chunk {
            let chunk: Vec<i16> = self.pending.drain(..self.samples_per_chunk).collect();
            out.push(pcm16le(&chunk));
        }
        out
    }

    /// The short tail left at stop, if any (mac `flush()` behaviour).
    fn flush(&mut self) -> Option<Vec<u8>> {
        if self.pending.is_empty() {
            None
        } else {
            Some(pcm16le(&std::mem::take(&mut self.pending)))
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn pcm16le(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg_attr(not(windows), allow(dead_code))]
fn f32_to_i16(s: f32) -> i16 {
    (s.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

/// RMS over full scale of PCM16 samples (the brain's `voiced()` measure).
fn rms_i16(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples
        .iter()
        .map(|s| {
            let f = *s as f64 / 32768.0;
            f * f
        })
        .sum();
    (sum / samples.len() as f64).sqrt() as f32
}

/// Level 0.0-1.0 for UI rings: dBFS -50..0 mapped linearly (mac
/// `AudioLevel.level`).
fn level_from_rms(rms: f32) -> f32 {
    if rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db + 50.0) / 50.0).clamp(0.0, 1.0)
}

/// Barge-in state machine, fed one mic chunk at a time. Pure and
/// clock-injected (`playing_for_ms` = how long the current playback
/// episode has been audible, `None` when nothing is playing).
#[derive(Debug, Clone)]
#[cfg_attr(not(windows), allow(dead_code))]
struct BargeInDetector {
    cfg: BargeInConfig,
    loud_streak: u32,
    /// Latched after firing until playback stops, so one interruption
    /// produces exactly one event.
    latched: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl BargeInDetector {
    fn new(cfg: BargeInConfig) -> Self {
        BargeInDetector {
            cfg,
            loud_streak: 0,
            latched: false,
        }
    }

    /// Returns true exactly once when the user barges in.
    fn feed(&mut self, chunk_rms: f32, playing_for_ms: Option<u64>) -> bool {
        if !self.cfg.enabled {
            return false;
        }
        let Some(playing_for) = playing_for_ms else {
            self.loud_streak = 0;
            self.latched = false;
            return false;
        };
        if self.latched || playing_for < self.cfg.grace_ms as u64 {
            return false;
        }
        if chunk_rms >= self.cfg.threshold_rms {
            self.loud_streak += 1;
            if self.loud_streak >= self.cfg.consecutive_chunks.max(1) {
                self.loud_streak = 0;
                self.latched = true;
                return true;
            }
        } else {
            self.loud_streak = 0;
        }
        false
    }
}

/// Mono f32 playback queue at the output device's rate, capped. The output
/// callback drains it into interleaved device frames; silence when empty.
#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
struct PlaybackQueue {
    samples: VecDeque<f32>,
    cap: usize,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl PlaybackQueue {
    fn new(device_rate: u32) -> Self {
        PlaybackQueue {
            samples: VecDeque::new(),
            cap: device_rate as usize * MAX_PLAYBACK_MS as usize / 1000,
        }
    }

    /// Queue samples; returns how many were accepted (tail dropped at cap).
    fn push(&mut self, input: &[f32]) -> usize {
        let room = self.cap.saturating_sub(self.samples.len());
        let take = room.min(input.len());
        self.samples.extend(&input[..take]);
        take
    }

    fn clear(&mut self) {
        self.samples.clear();
    }

    fn len(&self) -> usize {
        self.samples.len()
    }

    /// Fill `out` (interleaved, `channels` per frame) from the queue,
    /// duplicating mono to every channel; remainder is silence.
    fn drain_interleaved(&mut self, out: &mut [f32], channels: usize) {
        let channels = channels.max(1);
        for frame in out.chunks_mut(channels) {
            let s = self.samples.pop_front().unwrap_or(0.0);
            frame.fill(s);
        }
    }
}

// ---------------------------------------------------------------------------
// Shared playback state (mic thread, output thread, caller thread)
// ---------------------------------------------------------------------------

#[cfg_attr(not(windows), allow(dead_code))]
struct PlaybackShared {
    queue: Mutex<PlaybackQueue>,
    /// When the queued audio will finish playing, and when the current
    /// episode started being audible. Barge-in and `is_playing` read these
    /// instead of trusting queue length alone (the output callback drains
    /// ahead of the speakers by one device buffer).
    episode: Mutex<Option<(Instant, Instant)>>, // (started, ends)
    device_rate: u32,
    resampler: Mutex<Resampler>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl PlaybackShared {
    fn new(device_rate: u32) -> Self {
        PlaybackShared {
            queue: Mutex::new(PlaybackQueue::new(device_rate)),
            episode: Mutex::new(None),
            device_rate,
            resampler: Mutex::new(Resampler::new(LIVE_SAMPLE_RATE, device_rate)),
        }
    }

    /// Queue PCM16LE 24 kHz mono; returns milliseconds accepted.
    fn enqueue_pcm(&self, pcm: &[u8]) -> u32 {
        let samples: Vec<i16> = pcm
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        if samples.is_empty() {
            return 0;
        }
        let mono: Vec<f32> = samples.iter().map(|s| *s as f32 / 32768.0).collect();
        let mut converted = Vec::new();
        self.resampler
            .lock()
            .unwrap()
            .process(&mono, &mut converted);
        let accepted = self.queue.lock().unwrap().push(&converted);
        if accepted == 0 {
            return 0;
        }
        let dur = Duration::from_secs_f64(accepted as f64 / self.device_rate as f64);
        let now = Instant::now();
        let mut ep = self.episode.lock().unwrap();
        match *ep {
            Some((started, ends)) if ends > now => *ep = Some((started, ends + dur)),
            _ => *ep = Some((now, now + dur)),
        }
        (accepted as u64 * 1000 / self.device_rate as u64) as u32
    }

    /// Barge-in / flush: drop everything queued (mac `VoicePlayer.flush`).
    fn interrupt(&self) {
        self.queue.lock().unwrap().clear();
        *self.episode.lock().unwrap() = None;
    }

    fn is_playing(&self) -> bool {
        matches!(*self.episode.lock().unwrap(), Some((_, ends)) if ends > Instant::now())
    }

    /// Milliseconds the current episode has been audible, if playing.
    fn playing_for_ms(&self) -> Option<u64> {
        let ep = *self.episode.lock().unwrap();
        match ep {
            Some((started, ends)) if ends > Instant::now() => {
                Some(started.elapsed().as_millis() as u64)
            }
            _ => None,
        }
    }

    fn queued_ms(&self) -> u32 {
        (self.queue.lock().unwrap().len() as u64 * 1000 / self.device_rate as u64) as u32
    }
}

// ---------------------------------------------------------------------------
// Public handle
// ---------------------------------------------------------------------------

/// Live audio session: one mic stream + one playback stream, full duplex.
/// Hold it in Tauri state behind a `Mutex`; all methods are quick and
/// non-blocking (device open in `start` excepted).
pub struct LiveAudio {
    inner: Option<Running>,
    config: LiveAudioConfig,
    sink: Option<LiveAudioSink>,
}

struct Running {
    playback: Arc<PlaybackShared>,
    #[cfg(windows)]
    streams: win::Streams,
    #[cfg(windows)]
    mic: Arc<Mutex<win::MicPipeline>>,
    sink: LiveAudioSink,
}

impl Default for LiveAudio {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveAudio {
    pub fn new() -> Self {
        LiveAudio {
            inner: None,
            config: LiveAudioConfig::default(),
            sink: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.inner.is_some()
    }

    pub fn config(&self) -> &LiveAudioConfig {
        &self.config
    }

    /// Open mic + speaker and start streaming. Mic chunks and levels go to
    /// `sink` (see threading contract on [`LiveAudioEvent`]). Playback is
    /// silent until [`play_pcm`](Self::play_pcm) queues agent voice.
    ///
    /// A saved device id that no longer exists falls back to the Windows
    /// default and reports [`LiveAudioEvent::DeviceFallback`]; no device at
    /// all is [`LiveAudioError::NoInputDevice`] /
    /// [`LiveAudioError::NoOutputDevice`], refused mic access is
    /// [`LiveAudioError::PermissionDenied`].
    pub fn start(&mut self, config: LiveAudioConfig, sink: LiveAudioSink) -> Result<()> {
        if self.inner.is_some() {
            return Err(LiveAudioError::AlreadyRunning);
        }
        self.config = config;
        self.sink = Some(sink.clone());
        self.inner = Some(open(&self.config, sink)?);
        Ok(())
    }

    /// Stop both streams. The mic tail chunk (< one chunk) is flushed to
    /// the sink first, like the mac client; queued playback is dropped.
    /// Safe to call when already stopped.
    pub fn stop(&mut self) {
        if let Some(running) = self.inner.take() {
            running.shutdown();
        }
    }

    /// Change devices (settings pickers). Restarts the streams in place if
    /// running, keeping the same sink; otherwise just stores the choice
    /// for the next `start`.
    pub fn set_devices(
        &mut self,
        input_device_id: Option<String>,
        output_device_id: Option<String>,
    ) -> Result<()> {
        self.config.input_device_id = input_device_id;
        self.config.output_device_id = output_device_id;
        if self.inner.is_some() {
            let sink = self.sink.clone().expect("running implies sink");
            self.stop();
            self.inner = Some(open(&self.config, sink)?);
        }
        Ok(())
    }

    /// Queue agent voice: PCM16LE mono 24 kHz, any length (streaming chunks
    /// from the brain are fine; odd trailing byte is dropped). Returns
    /// milliseconds accepted — less than offered only if the 60 s queue cap
    /// was hit. Emits [`LiveAudioEvent::PlaybackLevel`].
    pub fn play_pcm(&self, pcm: &[u8]) -> Result<u32> {
        let running = self.inner.as_ref().ok_or(LiveAudioError::NotRunning)?;
        let samples: Vec<i16> = pcm
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        if !samples.is_empty() {
            (running.sink)(LiveAudioEvent::PlaybackLevel(level_from_rms(rms_i16(
                &samples,
            ))));
        }
        Ok(running.playback.enqueue_pcm(pcm))
    }

    /// Cut queued agent voice now (barge-in, live.stop, brain
    /// `live.activity` interrupted). Mic capture is unaffected.
    pub fn interrupt_playback(&self) {
        if let Some(running) = &self.inner {
            running.playback.interrupt();
        }
    }

    /// True while agent voice is queued or still draining to the speakers.
    pub fn is_playing(&self) -> bool {
        self.inner
            .as_ref()
            .map(|r| r.playback.is_playing())
            .unwrap_or(false)
    }

    /// Milliseconds of agent voice still queued (excludes the device
    /// buffer already handed to WASAPI).
    pub fn queued_playback_ms(&self) -> u32 {
        self.inner
            .as_ref()
            .map(|r| r.playback.queued_ms())
            .unwrap_or(0)
    }
}

impl Drop for LiveAudio {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Running {
    fn shutdown(self) {
        #[cfg(windows)]
        {
            // Drop streams first so no callback can fire while we flush.
            drop(self.streams);
            if let Some(tail) = self.mic.lock().unwrap().chunker.flush() {
                (self.sink)(LiveAudioEvent::MicChunk(tail));
            }
        }
        self.playback.interrupt();
    }
}

/// List microphones for a settings picker (default flagged).
pub fn list_input_devices() -> Result<Vec<AudioDeviceInfo>> {
    #[cfg(windows)]
    {
        win::list_devices(true)
    }
    #[cfg(not(windows))]
    {
        Err(unsupported())
    }
}

/// List speakers/headphones for a settings picker (default flagged).
pub fn list_output_devices() -> Result<Vec<AudioDeviceInfo>> {
    #[cfg(windows)]
    {
        win::list_devices(false)
    }
    #[cfg(not(windows))]
    {
        Err(unsupported())
    }
}

#[cfg(not(windows))]
fn unsupported() -> LiveAudioError {
    LiveAudioError::Unsupported("live audio is Windows-only (WASAPI)".into())
}

fn open(config: &LiveAudioConfig, sink: LiveAudioSink) -> Result<Running> {
    #[cfg(windows)]
    {
        win::open(config, sink)
    }
    #[cfg(not(windows))]
    {
        let _ = (config, sink);
        Err(unsupported())
    }
}

// ---------------------------------------------------------------------------
// Windows / WASAPI implementation
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win {
    use super::*;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{BufferSize, Device, ErrorKind, SampleFormat, Stream, StreamConfig};
    use std::str::FromStr;

    pub struct Streams {
        _input: Stream,
        _output: Stream,
    }

    /// Capture-side conversion state, shared between the WASAPI callback
    /// and `stop` (tail flush).
    pub struct MicPipeline {
        resampler: Resampler,
        pub chunker: Chunker,
        barge: BargeInDetector,
        channels: usize,
    }

    fn map_err(e: cpal::Error, input: bool) -> LiveAudioError {
        let msg = e.to_string();
        match e.kind() {
            ErrorKind::PermissionDenied => LiveAudioError::PermissionDenied(msg),
            ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated => {
                if input {
                    LiveAudioError::NoInputDevice
                } else {
                    LiveAudioError::NoOutputDevice
                }
            }
            ErrorKind::DeviceBusy => LiveAudioError::DeviceBusy(msg),
            ErrorKind::UnsupportedConfig | ErrorKind::UnsupportedOperation => {
                LiveAudioError::Unsupported(msg)
            }
            _ => LiveAudioError::Stream(msg),
        }
    }

    fn device_info(device: &Device, default_id: Option<&str>) -> Option<AudioDeviceInfo> {
        let id = device.id().ok()?.to_string();
        let name = device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| device.to_string());
        Some(AudioDeviceInfo {
            is_default: default_id == Some(id.as_str()),
            id,
            name,
        })
    }

    pub fn list_devices(input: bool) -> Result<Vec<AudioDeviceInfo>> {
        let host = cpal::default_host();
        let default = if input {
            host.default_input_device()
        } else {
            host.default_output_device()
        };
        let default_id = default
            .as_ref()
            .and_then(|d| d.id().ok())
            .map(|id| id.to_string());
        let devices = if input {
            host.input_devices()
        } else {
            host.output_devices()
        }
        .map_err(|e| map_err(e, input))?;
        Ok(devices
            .filter_map(|d| device_info(&d, default_id.as_deref()))
            .collect())
    }

    /// Resolve a saved id (or `None` = default). A vanished saved device
    /// falls back to the default with a `DeviceFallback` event, like the
    /// mac client keeping the default when its saved device disappears.
    fn resolve(
        host: &cpal::Host,
        wanted: Option<&str>,
        input: bool,
        sink: &LiveAudioSink,
    ) -> Result<Device> {
        let default = || {
            if input {
                host.default_input_device()
            } else {
                host.default_output_device()
            }
        };
        let no_device = || {
            if input {
                LiveAudioError::NoInputDevice
            } else {
                LiveAudioError::NoOutputDevice
            }
        };
        let Some(wanted) = wanted else {
            return default().ok_or_else(no_device);
        };
        // Saved ids are cpal DeviceId strings; also accept a bare name so
        // settings written by hand (or an older build) still resolve.
        let found = cpal::DeviceId::from_str(wanted)
            .ok()
            .and_then(|id| host.device_by_id(&id))
            .or_else(|| {
                let devices = if input {
                    host.input_devices().ok()
                } else {
                    host.output_devices().ok()
                }?;
                devices.into_iter().find(|d| {
                    d.description()
                        .map(|desc| desc.name() == wanted)
                        .unwrap_or(false)
                })
            });
        match found {
            Some(device) => Ok(device),
            None => {
                let fallback = default().ok_or_else(no_device)?;
                let used = device_info(&fallback, None)
                    .map(|i| i.name)
                    .unwrap_or_else(|| "default".into());
                sink(LiveAudioEvent::DeviceFallback {
                    requested: wanted.to_string(),
                    used,
                });
                Ok(fallback)
            }
        }
    }

    // Sample conversion for the formats WASAPI shared mode actually offers.
    trait ToF32: cpal::SizedSample {
        fn to_f32(self) -> f32;
    }
    trait FromF32: cpal::SizedSample {
        fn from_f32(s: f32) -> Self;
    }
    macro_rules! sample_conv {
        ($t:ty, $to:expr, $from:expr) => {
            impl ToF32 for $t {
                fn to_f32(self) -> f32 {
                    let f: fn($t) -> f32 = $to;
                    f(self)
                }
            }
            impl FromF32 for $t {
                fn from_f32(s: f32) -> Self {
                    let f: fn(f32) -> $t = $from;
                    f(s)
                }
            }
        };
    }
    sample_conv!(f32, |s| s, |s| s.clamp(-1.0, 1.0));
    sample_conv!(i16, |s| s as f32 / 32768.0, |s| f32_to_i16(s));
    sample_conv!(u16, |s| (s as f32 - 32768.0) / 32768.0, |s| {
        (s.clamp(-1.0, 1.0) * 32767.0 + 32768.0).round() as u16
    });
    sample_conv!(i32, |s| s as f32 / 2147483648.0, |s| {
        (s.clamp(-1.0, 1.0) * 2147483647.0).round() as i32
    });
    sample_conv!(i8, |s| s as f32 / 128.0, |s| {
        (s.clamp(-1.0, 1.0) * 127.0).round() as i8
    });
    sample_conv!(u8, |s| (s as f32 - 128.0) / 128.0, |s| {
        (s.clamp(-1.0, 1.0) * 127.0 + 128.0).round() as u8
    });

    fn build_input<T: ToF32>(
        device: &Device,
        cfg: StreamConfig,
        mic: Arc<Mutex<MicPipeline>>,
        playback: Arc<PlaybackShared>,
        sink: LiveAudioSink,
    ) -> Result<Stream> {
        let err_sink = sink.clone();
        device
            .build_input_stream(
                cfg,
                move |data: &[T], _info| {
                    let mut pipe = mic.lock().unwrap();
                    let channels = pipe.channels.max(1);
                    // Downmix to mono by averaging (mac takes ch 0 only for
                    // discrete layouts; WASAPI shared formats are standard
                    // layouts, where averaging is correct).
                    let mono: Vec<f32> = data
                        .chunks_exact(channels)
                        .map(|frame| {
                            frame.iter().map(|s| s.to_f32()).sum::<f32>() / channels as f32
                        })
                        .collect();
                    let mut resampled = Vec::new();
                    pipe.resampler.process(&mono, &mut resampled);
                    let samples: Vec<i16> = resampled.iter().map(|s| f32_to_i16(*s)).collect();
                    let chunks = pipe.chunker.push(&samples);
                    for chunk in chunks {
                        let pcm: Vec<i16> = chunk
                            .chunks_exact(2)
                            .map(|b| i16::from_le_bytes([b[0], b[1]]))
                            .collect();
                        let rms = rms_i16(&pcm);
                        if pipe.barge.feed(rms, playback.playing_for_ms()) {
                            playback.interrupt();
                            sink(LiveAudioEvent::BargeIn);
                        }
                        sink(LiveAudioEvent::MicLevel(level_from_rms(rms)));
                        sink(LiveAudioEvent::MicChunk(chunk));
                    }
                },
                move |e| err_sink(LiveAudioEvent::StreamError(map_err(e, true))),
                None,
            )
            .map_err(|e| map_err(e, true))
    }

    fn build_output<T: FromF32>(
        device: &Device,
        cfg: StreamConfig,
        playback: Arc<PlaybackShared>,
        sink: LiveAudioSink,
    ) -> Result<Stream> {
        let channels = cfg.channels as usize;
        device
            .build_output_stream(
                cfg,
                move |data: &mut [T], _info| {
                    // Drain via a scratch f32 buffer so PlaybackQueue stays
                    // format-agnostic; one small alloc per device buffer.
                    let mut scratch = vec![0.0f32; data.len()];
                    playback
                        .queue
                        .lock()
                        .unwrap()
                        .drain_interleaved(&mut scratch, channels);
                    for (dst, src) in data.iter_mut().zip(scratch) {
                        *dst = T::from_f32(src);
                    }
                },
                move |e| sink(LiveAudioEvent::StreamError(map_err(e, false))),
                None,
            )
            .map_err(|e| map_err(e, false))
    }

    pub fn open(config: &LiveAudioConfig, sink: LiveAudioSink) -> Result<Running> {
        let host = cpal::default_host(); // WASAPI on Windows.
        let input = resolve(&host, config.input_device_id.as_deref(), true, &sink)?;
        let output = resolve(&host, config.output_device_id.as_deref(), false, &sink)?;

        // Native shared-mode formats; we convert. BufferSize::Default lets
        // WASAPI pick its period (typically 10 ms).
        let in_supported = input.default_input_config().map_err(|e| map_err(e, true))?;
        let out_supported = output
            .default_output_config()
            .map_err(|e| map_err(e, false))?;
        let in_cfg = StreamConfig {
            buffer_size: BufferSize::Default,
            ..in_supported.config()
        };
        let out_cfg = StreamConfig {
            buffer_size: BufferSize::Default,
            ..out_supported.config()
        };

        let playback = Arc::new(PlaybackShared::new(out_cfg.sample_rate));
        let mic = Arc::new(Mutex::new(MicPipeline {
            resampler: Resampler::new(in_cfg.sample_rate, LIVE_SAMPLE_RATE),
            chunker: Chunker::new(config.chunk_samples()),
            barge: BargeInDetector::new(config.barge_in),
            channels: in_cfg.channels as usize,
        }));

        macro_rules! input_stream {
            ($t:ty) => {
                build_input::<$t>(&input, in_cfg, mic.clone(), playback.clone(), sink.clone())
            };
        }
        let input_stream = match in_supported.sample_format() {
            SampleFormat::F32 => input_stream!(f32),
            SampleFormat::I16 => input_stream!(i16),
            SampleFormat::U16 => input_stream!(u16),
            SampleFormat::I32 => input_stream!(i32),
            SampleFormat::I8 => input_stream!(i8),
            SampleFormat::U8 => input_stream!(u8),
            other => Err(LiveAudioError::Unsupported(format!(
                "microphone sample format {other:?}"
            ))),
        }?;

        macro_rules! output_stream {
            ($t:ty) => {
                build_output::<$t>(&output, out_cfg, playback.clone(), sink.clone())
            };
        }
        let output_stream = match out_supported.sample_format() {
            SampleFormat::F32 => output_stream!(f32),
            SampleFormat::I16 => output_stream!(i16),
            SampleFormat::U16 => output_stream!(u16),
            SampleFormat::I32 => output_stream!(i32),
            SampleFormat::I8 => output_stream!(i8),
            SampleFormat::U8 => output_stream!(u8),
            other => Err(LiveAudioError::Unsupported(format!(
                "speaker sample format {other:?}"
            ))),
        }?;

        // cpal streams start stopped. Playback first so the agent can speak
        // the moment the mic opens; if mic play() is refused (privacy),
        // surface that error and drop both streams.
        output_stream.play().map_err(|e| map_err(e, false))?;
        input_stream.play().map_err(|e| map_err(e, true))?;

        Ok(Running {
            playback,
            streams: Streams {
                _input: input_stream,
                _output: output_stream,
            },
            mic,
            sink,
        })
    }
}

// ---------------------------------------------------------------------------
// Tests (pure DSP; run on any platform)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunker_emits_40ms_pcm16le_and_flushes_tail() {
        let mut c = Chunker::new(960);
        assert!(c.push(&vec![1i16; 500]).is_empty());
        let chunks = c.push(&vec![2i16; 500]);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].len(), 1920);
        assert_eq!(&chunks[0][..2], &1i16.to_le_bytes());
        assert_eq!(&chunks[0][1000..1002], &2i16.to_le_bytes());
        let tail = c.flush().expect("40 samples left");
        assert_eq!(tail.len(), 80);
        assert!(c.flush().is_none());
    }

    #[test]
    fn resampler_48k_to_24k_halves_and_averages() {
        let mut r = Resampler::new(48_000, 24_000);
        let input: Vec<f32> = (0..4800)
            .map(|i| if i % 2 == 0 { 1.0 } else { 0.0 })
            .collect();
        let mut out = Vec::new();
        r.process(&input, &mut out);
        assert_eq!(out.len(), 2400);
        // Box average of (1,0) pairs, not aliasing picks of 1.0.
        assert!(out.iter().all(|s| (s - 0.5).abs() < 1e-6));
    }

    #[test]
    fn resampler_streaming_carry_keeps_rate() {
        // 44.1k -> 24k in awkward callback sizes must not drift or drop.
        let mut r = Resampler::new(44_100, 24_000);
        let mut out = Vec::new();
        let mut fed = 0;
        while fed < 44_100 {
            let n = 441.min(44_100 - fed);
            r.process(&vec![0.25f32; n], &mut out);
            fed += n;
        }
        assert!((out.len() as i64 - 24_000).abs() <= 2, "got {}", out.len());
        assert!(out.iter().all(|s| (s - 0.25).abs() < 1e-6));
    }

    #[test]
    fn resampler_24k_to_48k_upsamples() {
        let mut r = Resampler::new(24_000, 48_000);
        let mut out = Vec::new();
        r.process(&[0.0, 1.0, 0.0, -1.0], &mut out);
        assert!(out.len() >= 6 && out.len() <= 8, "got {}", out.len());
        assert_eq!(out[0], 0.0);
    }

    #[test]
    fn level_mapping_matches_mac() {
        assert_eq!(level_from_rms(0.0), 0.0);
        assert!((level_from_rms(1.0) - 1.0).abs() < 1e-6);
        // -25 dBFS is halfway up the -50..0 scale.
        let rms = 10f32.powf(-25.0 / 20.0);
        assert!((level_from_rms(rms) - 0.5).abs() < 0.01);
    }

    #[test]
    fn barge_in_needs_sustained_speech_while_playing() {
        let mut d = BargeInDetector::new(BargeInConfig::default());
        // Loud but nothing playing: never fires.
        for _ in 0..10 {
            assert!(!d.feed(0.5, None));
        }
        // Inside the grace window: never fires.
        for _ in 0..10 {
            assert!(!d.feed(0.5, Some(50)));
        }
        // Two loud chunks then quiet: streak resets.
        assert!(!d.feed(0.5, Some(500)));
        assert!(!d.feed(0.5, Some(540)));
        assert!(!d.feed(0.001, Some(580)));
        // Three sustained loud chunks: fires once, then latched.
        assert!(!d.feed(0.5, Some(620)));
        assert!(!d.feed(0.5, Some(660)));
        assert!(d.feed(0.5, Some(700)));
        assert!(!d.feed(0.5, Some(740)));
        // Playback ends -> re-arms for the next episode.
        assert!(!d.feed(0.0, None));
        assert!(!d.feed(0.5, Some(500)));
        assert!(!d.feed(0.5, Some(540)));
        assert!(d.feed(0.5, Some(580)));
    }

    #[test]
    fn barge_in_disabled_never_fires() {
        let cfg = BargeInConfig {
            enabled: false,
            ..BargeInConfig::default()
        };
        let mut d = BargeInDetector::new(cfg);
        for _ in 0..10 {
            assert!(!d.feed(1.0, Some(10_000)));
        }
    }

    #[test]
    fn playback_queue_caps_and_drains_interleaved() {
        let mut q = PlaybackQueue::new(1000); // cap = 60_000 samples
        assert_eq!(q.push(&vec![0.5; 70_000]), 60_000);
        q.clear();
        assert_eq!(q.push(&[0.1, 0.2]), 2);
        let mut out = [9.0f32; 6];
        q.drain_interleaved(&mut out, 2);
        assert_eq!(out, [0.1, 0.1, 0.2, 0.2, 0.0, 0.0]);
    }

    #[test]
    fn playback_shared_episode_and_interrupt() {
        let p = PlaybackShared::new(24_000);
        assert!(!p.is_playing());
        // 100 ms of silence-valued PCM still counts as playing.
        let ms = p.enqueue_pcm(&vec![0u8; 4800]);
        assert_eq!(ms, 100);
        assert!(p.is_playing());
        assert_eq!(p.queued_ms(), 100);
        p.interrupt();
        assert!(!p.is_playing());
        assert_eq!(p.queued_ms(), 0);
        assert_eq!(p.playing_for_ms(), None);
    }

    #[test]
    fn config_chunk_ms_clamps_to_mac_range() {
        let mut cfg = LiveAudioConfig::default();
        assert_eq!(cfg.chunk_samples(), 960);
        cfg.chunk_ms = 5;
        assert_eq!(cfg.chunk_samples(), 480);
        cfg.chunk_ms = 500;
        assert_eq!(cfg.chunk_samples(), 960);
    }

    #[test]
    fn error_kinds_are_stable() {
        assert_eq!(LiveAudioError::NoInputDevice.kind(), "no-mic");
        assert_eq!(
            LiveAudioError::PermissionDenied("x".into()).kind(),
            "permission"
        );
    }
}
