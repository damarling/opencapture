//! Records the primary monitor with Windows Graphics Capture and Media Foundation.
use crate::audio;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::encoder::{AudioSettingsBuilder, AudioSettingsSubType, ContainerSettingsBuilder, VideoEncoder, VideoSettingsBuilder, VideoSettingsSubType};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::*;

type Error = Box<dyn std::error::Error + Send + Sync>;

struct State {
    encoder: Option<VideoEncoder>,
    recorded: Duration, // time before the current stretch, pauses excluded
    since: Option<Instant>, // None while paused
    next_frame: Duration,
    last: Vec<u8>,
    error: Option<String>,
}

impl State {
    fn time(&self) -> Duration { self.recorded + self.since.map_or(Duration::ZERO, |s| s.elapsed()) }
}

type Shared = Arc<Mutex<State>>;

/// Scales BGRA to the target size (4 samples per pixel) and flips it bottom-up, as the encoder expects.
fn resize(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize, out: &mut Vec<u8>) {
    out.resize(dw * dh * 4, 0);
    if (sw, sh) == (dw, dh) {
        for (row, line) in out.chunks_exact_mut(dw * 4).rev().zip(src.chunks_exact(sw * 4)) {
            row.copy_from_slice(line);
        }
        return;
    }
    let at = |i: usize, q: usize, from: usize, to: usize| (i * 4 + q) * from / (to * 4);
    let columns: Vec<[usize; 2]> = (0..dw).map(|x| [at(x, 1, sw, dw) * 4, at(x, 3, sw, dw) * 4]).collect();
    for (y, row) in out.chunks_exact_mut(dw * 4).rev().enumerate() {
        let (a, b) = (at(y, 1, sh, dh) * sw * 4, at(y, 3, sh, dh) * sw * 4);
        for (pixel, [l, r]) in row.chunks_exact_mut(4).zip(&columns) {
            for c in 0..4 {
                let sum = src[a + l + c] as u16 + src[a + r + c] as u16 + src[b + l + c] as u16 + src[b + r + c] as u16;
                pixel[c] = (sum / 4) as u8;
            }
        }
    }
}

struct Capture { state: Shared, width: usize, height: usize, step: Duration, raw: Vec<u8>, scaled: Vec<u8> }

impl GraphicsCaptureApiHandler for Capture {
    type Flags = (Shared, usize, usize, u32);
    type Error = Error;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Error> {
        let (state, width, height, fps) = ctx.flags;
        Ok(Self { state, width, height, step: Duration::from_secs(1) / fps, raw: Vec::new(), scaled: Vec::new() })
    }

    fn on_frame_arrived(&mut self, frame: &mut Frame, _: InternalCaptureControl) -> Result<(), Error> {
        {
            let mut state = self.state.lock().map_err(|_| "lock")?;
            let now = state.time();
            // Skip while paused, and skip extra frames from high refresh rate screens.
            if state.since.is_none() || now + self.step / 4 < state.next_frame { return Ok(()); }
            state.next_frame = (state.next_frame + self.step).max(now);
        }
        let buffer = frame.buffer()?;
        let (w, h) = (buffer.width() as usize, buffer.height() as usize);
        let pixels = buffer.as_nopadding_buffer(&mut self.raw);
        resize(pixels, w, h, self.width, self.height, &mut self.scaled);
        let mut state = self.state.lock().map_err(|_| "lock")?;
        let ticks = (state.time().as_nanos() / 100) as i64;
        if let Some(encoder) = state.encoder.as_mut() {
            if let Err(e) = encoder.send_frame_buffer(&self.scaled, ticks) { state.error = Some(e.to_string()); }
        }
        state.last.clone_from(&self.scaled);
        Ok(())
    }
}

pub struct Recorder {
    state: Shared,
    capture: Option<CaptureControl<Capture, Error>>,
    audio: Option<audio::Audio>,
}

impl Recorder {
    /// `short_side` 0 means native size. `bits` is bits per pixel per frame.
    pub fn start(path: &Path, mic: bool, internal: bool, short_side: u32, fps: u32, bits: f64) -> Result<Self, Error> {
        let monitor = Monitor::primary()?;
        let (sw, sh) = (monitor.width()?, monitor.height()?);
        let scale = if short_side == 0 { 1.0 } else { (short_side as f64 / sw.min(sh) as f64).min(1.0) };
        let even = |v: u32| (v as f64 * scale) as u32 / 2 * 2;
        let (w, h) = (even(sw), even(sh));
        let sound = mic || internal;
        let encoder = VideoEncoder::new(
            VideoSettingsBuilder::new(w, h).sub_type(VideoSettingsSubType::H264).frame_rate(fps)
                .bitrate((w as f64 * h as f64 * fps as f64 * bits) as u32),
            AudioSettingsBuilder::new().sub_type(AudioSettingsSubType::AAC).sample_rate(48_000)
                .channel_count(2).bit_per_sample(16).bitrate(160_000).disabled(!sound),
            ContainerSettingsBuilder::new(),
            path,
        )?;
        let state = Arc::new(Mutex::new(State {
            encoder: Some(encoder), recorded: Duration::ZERO, since: Some(Instant::now()),
            next_frame: Duration::ZERO, last: Vec::new(), error: None,
        }));
        let settings = Settings::new(
            monitor, CursorCaptureSettings::Default, DrawBorderSettings::Default,
            SecondaryWindowSettings::Default, MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default, ColorFormat::Bgra8,
            (state.clone(), w as usize, h as usize, fps),
        );
        let capture = Capture::start_free_threaded(settings)?;
        let audio = if sound {
            let shared = state.clone();
            Some(audio::start(mic, internal, move |pcm| {
                let Ok(mut s) = shared.lock() else { return };
                if s.since.is_none() || s.last.is_empty() { return; } // paused, or no video yet
                if let Some(encoder) = s.encoder.as_mut() {
                    if let Err(e) = encoder.send_audio_buffer(pcm, 0) { s.error = Some(e.to_string()); }
                }
            })?)
        } else {
            None
        };
        Ok(Self { state, capture: Some(capture), audio })
    }

    pub fn toggle_pause(&self) -> bool {
        let Ok(mut s) = self.state.lock() else { return false };
        match s.since.take() {
            Some(since) => s.recorded += since.elapsed(),
            None => s.since = Some(Instant::now()),
        }
        s.since.is_none()
    }

    pub fn error(&self) -> Option<String> {
        if self.capture.as_ref().is_some_and(|c| c.is_finished()) { return Some("Capture stopped".into()); }
        self.state.lock().ok()?.error.clone()
    }

    pub fn stop(mut self) -> Result<(), Error> {
        self.audio.take();
        if let Some(c) = self.capture.take() { c.stop().map_err(|e| e.to_string())?; }
        let mut state = self.state.lock().map_err(|_| "lock")?;
        let ticks = (state.time().as_nanos() / 100) as i64;
        let last = std::mem::take(&mut state.last);
        let mut encoder = state.encoder.take().ok_or("already stopped")?;
        if last.is_empty() { return Err("No frames were captured".into()); }
        encoder.send_frame_buffer(&last, ticks)?; // hold a still screen until the end
        encoder.finish()?;
        Ok(())
    }
}
