//! H.264 screen encoder and MP4 writer built on the Android NDK media APIs.
mod mkv;

use std::fs::File;
use std::io::BufWriter;
use std::os::fd::BorrowedFd;
use jni::{objects::{JByteArray, JObject}, sys, JNIEnv};
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::collections::VecDeque;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

type Ptr = *mut c_void;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct BufferInfo { offset: i32, size: i32, pts_us: i64, flags: u32 }

#[cfg_attr(target_os = "android", link(name = "mediandk"))]
extern "C" {
    fn AMediaFormat_new() -> Ptr;
    fn AMediaFormat_delete(f: Ptr) -> i32;
    fn AMediaFormat_setString(f: Ptr, k: *const c_char, v: *const c_char);
    fn AMediaFormat_setInt32(f: Ptr, k: *const c_char, v: i32);
    fn AMediaFormat_setInt64(f: Ptr, k: *const c_char, v: i64);
    fn AMediaFormat_getBuffer(f: Ptr, k: *const c_char, data: *mut *const u8, size: *mut usize) -> bool;
    fn AMediaFormat_setFloat(f: Ptr, k: *const c_char, v: f32);
    fn AMediaCodec_setParameters(c: Ptr, f: Ptr) -> i32;
    fn AMediaCodec_createEncoderByType(mime: *const c_char) -> Ptr;
    fn AMediaCodec_configure(c: Ptr, f: Ptr, surface: Ptr, crypto: Ptr, flags: u32) -> i32;
    fn AMediaCodec_createInputSurface(c: Ptr, window: *mut Ptr) -> i32;
    fn AMediaCodec_start(c: Ptr) -> i32;
    fn AMediaCodec_stop(c: Ptr) -> i32;
    fn AMediaCodec_delete(c: Ptr) -> i32;
    fn AMediaCodec_signalEndOfInputStream(c: Ptr) -> i32;
    fn AMediaCodec_dequeueOutputBuffer(c: Ptr, info: *mut BufferInfo, timeout_us: i64) -> isize;
    fn AMediaCodec_getOutputBuffer(c: Ptr, index: usize, size: *mut usize) -> *mut u8;
    fn AMediaCodec_getOutputFormat(c: Ptr) -> Ptr;
    fn AMediaCodec_releaseOutputBuffer(c: Ptr, index: usize, render: bool) -> i32;
    fn AMediaCodec_dequeueInputBuffer(c: Ptr, timeout_us: i64) -> isize;
    fn AMediaCodec_getInputBuffer(c: Ptr, index: usize, size: *mut usize) -> *mut u8;
    fn AMediaCodec_queueInputBuffer(c: Ptr, index: usize, offset: std::ffi::c_long, size: usize, time: u64, flags: u32) -> i32;
    fn AMediaMuxer_new(fd: i32, format: i32) -> Ptr;
    fn AMediaMuxer_addTrack(m: Ptr, f: Ptr) -> isize;
    fn AMediaMuxer_start(m: Ptr) -> i32;
    fn AMediaMuxer_writeSampleData(m: Ptr, track: usize, data: *const u8, info: *const BufferInfo) -> i32;
    fn AMediaMuxer_stop(m: Ptr) -> i32;
    fn AMediaMuxer_delete(m: Ptr) -> i32;
}

#[cfg_attr(target_os = "android", link(name = "android"))]
extern "C" {
    fn ANativeWindow_toSurface(env: *mut sys::JNIEnv, window: Ptr) -> sys::jobject;
    fn ANativeWindow_release(window: Ptr);
}

const FLAG_CODEC_CONFIG: u32 = 2;
const FLAG_EOS: u32 = 4;
const FORMAT_CHANGED: isize = -2;

type Pcm = (Vec<u8>, i64); // 16-bit mono 48 kHz samples, timestamp in µs

/// (start, end) of each pause in µs on the monotonic clock; end is MAX while paused.
type Pauses = Arc<Mutex<Vec<(i64, i64)>>>;

/// Maps a capture time to a video time with the pauses cut out.
fn without_pauses(time: i64, pauses: &[(i64, i64)]) -> i64 {
    let removed: i64 = pauses.iter()
        .map(|&(start, end)| (time.min(end) - start).max(0))
        .sum();
    time - removed
}

/// Stops or resumes frames entering the encoder, so no encoded frame is ever thrown away.
unsafe fn suspend(codec: Ptr, on: bool) {
    let f = AMediaFormat_new();
    AMediaFormat_setInt32(f, c"drop-input-frames".as_ptr(), on as i32);
    AMediaCodec_setParameters(codec, f);
    AMediaFormat_delete(f);
}

/// Owns the native handles; Drop frees them on every exit path.
struct Encoder { video: Ptr, audio: Ptr, window: Ptr, muxer: Ptr, mkv_file: Option<File>, size: (u64, u64) }
// SAFETY: after setup, the handles are used by one thread only.
unsafe impl Send for Encoder {}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            for codec in [self.video, self.audio] {
                if !codec.is_null() {
                    AMediaCodec_stop(codec);
                    AMediaCodec_delete(codec);
                }
            }
            if !self.window.is_null() { ANativeWindow_release(self.window); }
            if !self.muxer.is_null() { AMediaMuxer_delete(self.muxer); }
        }
    }
}

unsafe fn codec(mime: &CStr, ints: &[(&CStr, i32)], max_fps: Option<i32>) -> Option<Ptr> {
    let c = AMediaCodec_createEncoderByType(mime.as_ptr());
    if c.is_null() { return None; }
    let f = AMediaFormat_new();
    AMediaFormat_setString(f, c"mime".as_ptr(), mime.as_ptr());
    for (key, value) in ints { AMediaFormat_setInt32(f, key.as_ptr(), *value); }
    // Video only: keep producing frames while the screen is static.
    AMediaFormat_setInt64(f, c"repeat-previous-frame-after".as_ptr(), 100_000);
    if let Some(fps) = max_fps { AMediaFormat_setFloat(f, c"max-fps-to-encoder".as_ptr(), fps as f32); }
    let null = std::ptr::null_mut();
    let status = AMediaCodec_configure(c, f, null, null, 1);
    AMediaFormat_delete(f);
    if status != 0 { AMediaCodec_delete(c); return None; }
    Some(c)
}

/// Reads the codec setup bytes (SPS/PPS or AAC config) from an output format.
unsafe fn setup_bytes(f: Ptr) -> Vec<u8> {
    let mut out = Vec::new();
    for key in [c"csd-0", c"csd-1"] {
        let (mut data, mut size) = (std::ptr::null(), 0);
        if AMediaFormat_getBuffer(f, key.as_ptr(), &mut data, &mut size) && !data.is_null() {
            out.extend_from_slice(std::slice::from_raw_parts(data, size));
        }
    }
    out
}

#[derive(Default)]
struct Mp4 {
    config: [Vec<u8>; 2],
    mkv: Option<mkv::Mkv<BufWriter<File>>>,
    tracks: [Option<usize>; 2],
    pending: Vec<(usize, Vec<u8>, BufferInfo)>, // held until every track is known
    started: bool,
    video_frames: u64,
    last_video: i64,
    pauses: Pauses,
    eos: [bool; 2],
}

impl Encoder {
    unsafe fn new(fd: i32, width: i32, height: i32, bitrate: i32, sound: bool, fps: i32, use_mkv: bool) -> Option<Self> {
        let null = std::ptr::null_mut();
        let mut e = Encoder { video: null, audio: null, window: null, muxer: null, mkv_file: None, size: (width as u64, height as u64) };
        e.video = codec(c"video/avc", &[
            (c"width", width), (c"height", height), (c"bitrate", bitrate),
            (c"frame-rate", fps), (c"i-frame-interval", 2),
            (c"color-format", 0x7F00_0789), // input comes from a Surface
        ], Some(fps))?;
        if AMediaCodec_createInputSurface(e.video, &mut e.window) != 0 || AMediaCodec_start(e.video) != 0 {
            return None;
        }
        if sound {
            e.audio = codec(c"audio/mp4a-latm", &[
                (c"sample-rate", 48_000), (c"channel-count", 1), (c"bitrate", 128_000),
                (c"aac-profile", 2), (c"max-input-size", 16_384),
            ], None)?;
            if AMediaCodec_start(e.audio) != 0 { return None; }
        }
        if use_mkv {
            // Duplicate the descriptor: Kotlin still owns and closes the original.
            e.mkv_file = Some(File::from(BorrowedFd::borrow_raw(fd).try_clone_to_owned().ok()?));
        } else {
            e.muxer = AMediaMuxer_new(fd, 0); // 0 = MP4
            if e.muxer.is_null() { return None; }
        }
        Some(e)
    }

    /// Takes one output buffer from a codec (0 = video, 1 = audio). False means a fatal error.
    unsafe fn drain(&self, id: usize, codec: Ptr, timeout: i64, mp4: &mut Mp4) -> bool {
        let mut info = BufferInfo::default();
        let index = AMediaCodec_dequeueOutputBuffer(codec, &mut info, timeout);
        if index == FORMAT_CHANGED && mp4.tracks[id].is_none() {
            let f = AMediaCodec_getOutputFormat(codec);
            let t = if self.muxer.is_null() {
                mp4.config[id] = setup_bytes(f);
                id as isize
            } else {
                AMediaMuxer_addTrack(self.muxer, f)
            };
            AMediaFormat_delete(f);
            if t < 0 { return false; }
            mp4.tracks[id] = Some(t as usize);
        } else if index >= 0 {
            let mut capacity = 0;
            let data = AMediaCodec_getOutputBuffer(codec, index as usize, &mut capacity);
            if !data.is_null() && info.size > 0 && info.flags & FLAG_CODEC_CONFIG == 0 {
                let bytes = std::slice::from_raw_parts(data.add(info.offset as usize), info.size as usize);
                let mut info = info;
                if id == 0 {
                    // Audio arrives with pauses already removed; video is adjusted here.
                    if let Ok(pauses) = mp4.pauses.lock() {
                        info.pts_us = without_pauses(info.pts_us, &pauses).max(mp4.last_video + 1);
                    }
                    mp4.last_video = info.pts_us;
                }
                mp4.pending.push((id, bytes.to_vec(), BufferInfo { offset: 0, ..info }));
                if id == 0 { mp4.video_frames += 1; }
            }
            AMediaCodec_releaseOutputBuffer(codec, index as usize, false);
            mp4.eos[id] |= info.flags & FLAG_EOS != 0;
        }
        if !mp4.started && mp4.video_frames > 0 && mp4.tracks[0].is_some() && (self.audio.is_null() || mp4.tracks[1].is_some()) {
            if let Some(file) = &self.mkv_file {
                let Ok(file) = file.try_clone() else { return false };
                let base = mp4.pending.iter().map(|p| p.2.pts_us).min().unwrap_or(0);
                let audio = (!self.audio.is_null()).then_some(mp4.config[1].as_slice());
                mp4.mkv = mkv::Mkv::new(BufWriter::new(file), self.size.0, self.size.1, &mp4.config[0], audio, base);
                if mp4.mkv.is_none() { return false; }
            } else if AMediaMuxer_start(self.muxer) != 0 {
                return false;
            }
            mp4.started = true;
        }
        if mp4.started {
            for (id, data, info) in mp4.pending.drain(..) {
                let Some(t) = mp4.tracks[id] else { return false };
                let ok = match mp4.mkv.as_mut() {
                    Some(m) => m.write(id, &data, info.pts_us).is_ok(),
                    None => AMediaMuxer_writeSampleData(self.muxer, t, data.as_ptr(), &info) == 0,
                };
                if !ok { return false; }
            }
        }
        true
    }

    /// Sends queued PCM to the audio encoder, then end-of-stream once stopping.
    unsafe fn feed(&self, queue: &mut VecDeque<Pcm>, end: bool, sent_end: &mut bool, last: &mut i64) {
        while !*sent_end && (!queue.is_empty() || end) {
            let index = AMediaCodec_dequeueInputBuffer(self.audio, 0);
            if index < 0 { return; }
            let mut capacity = 0;
            let buffer = AMediaCodec_getInputBuffer(self.audio, index as usize, &mut capacity);
            let (mut size, mut flags) = (0, 0);
            if let Some((mut data, time)) = queue.pop_front() {
                size = data.len().min(capacity & !1);
                std::ptr::copy_nonoverlapping(data.as_ptr(), buffer, size);
                *last = time;
                if size < data.len() {
                    let rest = data.split_off(size);
                    queue.push_front((rest, time + size as i64 * 1_000_000 / 96_000));
                }
            } else {
                flags = FLAG_EOS;
                *sent_end = true;
                *last += 20_000;
            }
            AMediaCodec_queueInputBuffer(self.audio, index as usize, 0, size, *last as u64, flags);
        }
    }

    /// Encodes until stopped. Returns true if the file is valid.
    unsafe fn run(self, stop: Arc<AtomicBool>, pcm: Receiver<Pcm>, pauses: Pauses) -> bool {
        let sound = !self.audio.is_null();
        let mut mp4 = Mp4 { pauses: pauses.clone(), ..Mp4::default() };
        let mut suspended = false;
        let (mut queue, mut sent_end, mut last) = (VecDeque::new(), false, 0);
        let mut deadline = None;
        while !(mp4.eos[0] && (mp4.eos[1] || !sound)) {
            let paused = pauses.lock().is_ok_and(|p| p.last().is_some_and(|l| l.1 == i64::MAX));
            if deadline.is_none() && paused != suspended {
                suspend(self.video, paused);
                suspended = paused;
            }
            if deadline.is_none() && stop.load(SeqCst) {
                if suspended { suspend(self.video, false); }
                AMediaCodec_signalEndOfInputStream(self.video);
                deadline = Some(Instant::now() + Duration::from_secs(3));
            }
            if deadline.is_some_and(|d| Instant::now() > d) { break; }
            if !self.drain(0, self.video, 10_000, &mut mp4) { return false; }
            if sound {
                queue.extend(pcm.try_iter());
                self.feed(&mut queue, deadline.is_some(), &mut sent_end, &mut last);
                if !self.drain(1, self.audio, 0, &mut mp4) { return false; }
            }
        }
        mp4.started && match mp4.mkv.take() {
            Some(m) => m.finish().is_ok(),
            None => AMediaMuxer_stop(self.muxer) == 0,
        }
    }
}

struct Session { stop: Arc<AtomicBool>, thread: JoinHandle<bool>, pcm: Sender<Pcm>, pauses: Pauses }
static SESSION: Mutex<Option<Session>> = Mutex::new(None);

/// Returns the Surface to mirror the screen into, or null on failure.
#[no_mangle]
pub extern "system" fn Java_org_opencapture_recorder_Native_start(
    env: JNIEnv, _this: JObject, fd: i32, width: i32, height: i32, bitrate: i32, sound: sys::jboolean, fps: i32, use_mkv: sys::jboolean,
) -> sys::jobject {
    let null = std::ptr::null_mut();
    let Ok(mut session) = SESSION.lock() else { return null };
    if session.is_some() { return null; }
    unsafe {
        let Some(encoder) = Encoder::new(fd, width, height, bitrate, sound != 0, fps, use_mkv != 0) else { return null };
        let surface = ANativeWindow_toSurface(env.get_raw(), encoder.window);
        if surface.is_null() { return null; }
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let (pcm, receiver) = channel();
        let pauses = Pauses::default();
        let shared = pauses.clone();
        let thread = std::thread::spawn(move || encoder.run(flag, receiver, shared));
        *session = Some(Session { stop, thread, pcm, pauses });
        surface
    }
}

#[no_mangle]
pub extern "system" fn Java_org_opencapture_recorder_Native_stop(_env: JNIEnv, _this: JObject) -> sys::jboolean {
    let Some(s) = SESSION.lock().ok().and_then(|mut s| s.take()) else { return 0 };
    s.stop.store(true, SeqCst);
    s.thread.join().unwrap_or(false) as sys::jboolean
}

#[no_mangle]
pub extern "system" fn Java_org_opencapture_recorder_Native_audio(
    env: JNIEnv, _this: JObject, data: JByteArray, time_us: i64,
) {
    let Ok(bytes) = env.convert_byte_array(&data) else { return };
    if let Ok(session) = SESSION.lock() {
        if let Some(s) = session.as_ref() { let _ = s.pcm.send((bytes, time_us)); }
    }
}

#[no_mangle]
pub extern "system" fn Java_org_opencapture_recorder_Native_pause(
    _env: JNIEnv, _this: JObject, paused: sys::jboolean, time_us: i64,
) {
    let Ok(session) = SESSION.lock() else { return };
    let Some(s) = session.as_ref() else { return };
    let Ok(mut pauses) = s.pauses.lock() else { return };
    let open = pauses.last().is_some_and(|l| l.1 == i64::MAX);
    if paused != 0 && !open {
        pauses.push((time_us, i64::MAX));
    } else if paused == 0 && open {
        if let Some(last) = pauses.last_mut() { last.1 = time_us; }
    }
}
