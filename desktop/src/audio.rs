//! Captures mic and/or system audio and streams the mix to FFmpeg as 48 kHz stereo floats.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Queue = Arc<Mutex<VecDeque<[f32; 2]>>>;

pub struct Audio { _streams: Vec<cpal::Stream>, running: Arc<AtomicBool>, pub port: u16 }

impl Drop for Audio {
    fn drop(&mut self) { self.running.store(false, SeqCst); }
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

pub fn start(mic: bool, internal: bool) -> Result<Audio, String> {
    let (mut streams, mut queues) = (Vec::new(), Vec::new());
    for (wanted, is_internal) in [(mic, false), (internal, true)] {
        if wanted {
            let (s, q) = open(is_internal)?;
            streams.push(s);
            queues.push(q);
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let running = Arc::new(AtomicBool::new(true));
    let flag = running.clone();
    std::thread::spawn(move || {
        let mut socket = loop {
            if !flag.load(SeqCst) { return; }
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        };
        if socket.set_nonblocking(false).is_err() { return; }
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
            let bytes: Vec<u8> = mix.iter().flatten().flat_map(|v| v.clamp(-1.0, 1.0).to_le_bytes()).collect();
            if socket.write_all(&bytes).is_err() { return; }
            sent = due;
        }
    });
    Ok(Audio { _streams: streams, running, port })
}
