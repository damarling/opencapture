//! Captures mic and/or system audio and streams the mix to the encoder as 48 kHz stereo 16-bit.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Queue = Arc<Mutex<VecDeque<[f32; 2]>>>;

/// Stops and joins the mixer thread when dropped.
pub struct Audio { _streams: Vec<cpal::Stream>, running: Arc<AtomicBool>, thread: Option<std::thread::JoinHandle<()>> }

impl Drop for Audio {
    fn drop(&mut self) {
        self.running.store(false, SeqCst);
        if let Some(t) = self.thread.take() { let _ = t.join(); }
    }
}

fn open(internal: bool) -> Result<(cpal::Stream, Queue), String> {
    let host = cpal::default_host();
    // On Windows, an input stream on an output device records what the PC is playing.
    let device = if internal { host.default_output_device() } else { host.default_input_device() }
        .ok_or("No audio device found")?;
    let config = if internal { device.default_output_config() } else { device.default_input_config() }
        .map_err(|e| e.to_string())?;
    let (channels, rate) = (config.channels() as usize, config.sample_rate().0 as f64);
    let queue = Queue::default();
    let sink = queue.clone();
    let mut position = 0.0;
    let stream = device.build_input_stream(
        &config.into(),
        move |data: &[f32], _: &cpal::InputCallbackInfo| {
            let Ok(mut q) = sink.lock() else { return };
            let frames = data.len() / channels;
            while position < frames as f64 { // simple resampling to 48 kHz
                let i = position as usize * channels;
                q.push_back([data[i], data[i + (channels > 1) as usize]]);
                position += rate / 48_000.0;
            }
            position -= frames as f64;
            while q.len() > 9_600 { q.pop_front(); } // never lag more than 200 ms
        },
        |e| eprintln!("audio: {e}"),
        None,
    ).map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok((stream, queue))
}

pub fn start(mic: bool, internal: bool, mut sink: impl FnMut(&[u8]) + Send + 'static) -> Result<Audio, String> {
    let (mut streams, mut queues) = (Vec::new(), Vec::new());
    for (wanted, is_internal) in [(mic, false), (internal, true)] {
        if wanted {
            let (s, q) = open(is_internal)?;
            streams.push(s);
            queues.push(q);
        }
    }
    let running = Arc::new(AtomicBool::new(true));
    let flag = running.clone();
    let thread = std::thread::spawn(move || {
        for q in &queues { if let Ok(mut q) = q.lock() { q.clear(); } }
        let (started, mut sent) = (Instant::now(), 0u64);
        while flag.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
            // Follow the clock: Windows sends no system audio during silence, so pad it.
            let due = (started.elapsed().as_secs_f64() * 48_000.0) as u64;
            let mut mix = vec![[0f32; 2]; (due - sent) as usize];
            for q in &queues {
                let Ok(mut q) = q.lock() else { return };
                for out in mix.iter_mut() {
                    let Some(s) = q.pop_front() else { break };
                    out[0] += s[0];
                    out[1] += s[1];
                }
            }
            sent = due;
            let bytes: Vec<u8> = mix.iter().flatten()
                .flat_map(|v| ((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).collect();
            sink(&bytes); // the recorder drops this while paused
        }
    });
    Ok(Audio { _streams: streams, running, thread: Some(thread) })
}
