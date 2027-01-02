//! Minimal Matroska writer for one H.264 track and an optional AAC track.
use std::io::{Result, Seek, SeekFrom, Write};

const CUES: [u8; 4] = [0x1C, 0x53, 0xBB, 0x6B];

/// An EBML element with an 8-byte size field.
fn el(id: &[u8], data: &[u8]) -> Vec<u8> {
    let size = (data.len() as u64 | 1 << 56).to_be_bytes();
    [id, &size, data].concat()
}
fn uint(id: &[u8], v: u64) -> Vec<u8> { el(id, &v.to_be_bytes()) }

/// Splits an Annex B stream (start code separated) into NAL units.
pub fn nals(data: &[u8]) -> Vec<&[u8]> {
    let starts: Vec<usize> = data.windows(3).enumerate()
        .filter(|(_, w)| *w == [0, 0, 1]).map(|(i, _)| i + 3).collect();
    starts.iter().enumerate().map(|(n, &from)| {
        let mut to = starts.get(n + 1).map_or(data.len(), |next| next - 3);
        while to > from && data[to - 1] == 0 { to -= 1; }
        &data[from..to]
    }).filter(|nal| !nal.is_empty()).collect()
}

/// Builds the avcC record Matroska needs from the encoder's SPS and PPS.
fn avcc(config: &[u8]) -> Option<Vec<u8>> {
    let list = nals(config);
    let sps = *list.iter().find(|n| n[0] & 31 == 7)?;
    let pps = *list.iter().find(|n| n[0] & 31 == 8)?;
    let mut out = vec![1, *sps.get(1)?, *sps.get(2)?, *sps.get(3)?, 0xFF, 0xE1];
    out.extend((sps.len() as u16).to_be_bytes());
    out.extend(sps);
    out.push(1);
    out.extend((pps.len() as u16).to_be_bytes());
    out.extend(pps);
    Some(out)
}

pub struct Mkv<W: Write + Seek> {
    out: W,
    segment: u64,
    duration_at: u64,
    cluster: Vec<u8>,
    cluster_time: i64,
    base_us: i64,
    end_ms: i64,
    cues: Vec<u8>,
}

impl<W: Write + Seek> Mkv<W> {
    /// `video` is SPS+PPS in Annex B form; `audio` is the AAC AudioSpecificConfig.
    pub fn new(mut out: W, width: u64, height: u64, video: &[u8], audio: Option<&[u8]>, base_us: i64) -> Option<Self> {
        let header = [
            uint(&[0x42, 0x86], 1), uint(&[0x42, 0xF7], 1), uint(&[0x42, 0xF2], 4), uint(&[0x42, 0xF3], 8),
            el(&[0x42, 0x82], b"matroska"), uint(&[0x42, 0x87], 4), uint(&[0x42, 0x85], 2),
        ].concat();
        out.write_all(&el(&[0x1A, 0x45, 0xDF, 0xA3], &header)).ok()?;
        out.write_all(&[0x18, 0x53, 0x80, 0x67, 1, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]).ok()?;
        let segment = out.stream_position().ok()?;
        out.write_all(&el(&[0xEC], &[0; 45])).ok()?; // room for the SeekHead

        let info = [
            uint(&[0x2A, 0xD7, 0xB1], 1_000_000), // times are in milliseconds
            el(&[0x4D, 0x80], b"OpenCapture"), el(&[0x57, 0x41], b"OpenCapture"),
            el(&[0x44, 0x89], &0f64.to_be_bytes()),
        ].concat();
        out.write_all(&el(&[0x15, 0x49, 0xA9, 0x66], &info)).ok()?;
        let duration_at = out.stream_position().ok()? - 8;

        let track = |number, kind, codec: &[u8], private: &[u8], settings: Vec<u8>| {
            el(&[0xAE], &[
                uint(&[0xD7], number), uint(&[0x73, 0xC5], number), uint(&[0x83], kind),
                el(&[0x86], codec), el(&[0x63, 0xA2], private), settings,
            ].concat())
        };
        let size = [uint(&[0xB0], width), uint(&[0xBA], height)].concat();
        let mut tracks = track(1, 1, b"V_MPEG4/ISO/AVC", &avcc(video)?, el(&[0xE0], &size));
        if let Some(config) = audio {
            let format = [el(&[0xB5], &48_000f64.to_be_bytes()), uint(&[0x9F], 2)].concat();
            tracks.extend(track(2, 2, b"A_AAC", config, el(&[0xE1], &format)));
        }
        out.write_all(&el(&[0x16, 0x54, 0xAE, 0x6B], &tracks)).ok()?;
        Some(Mkv { out, segment, duration_at, cluster: Vec::new(), cluster_time: 0, base_us, end_ms: 0, cues: Vec::new() })
    }

    /// Adds a frame. `track` is 0 for video (Annex B) and 1 for audio (raw AAC).
    pub fn write(&mut self, track: usize, data: &[u8], pts_us: i64) -> Result<()> {
        let time = ((pts_us - self.base_us) / 1000).max(0);
        let (mut key, mut frame) = (true, Vec::new());
        if track == 0 {
            key = false;
            for nal in nals(data) {
                key |= nal[0] & 31 == 5;
                frame.extend((nal.len() as u32).to_be_bytes());
                frame.extend(nal);
            }
        } else {
            frame.extend(data);
        }
        if self.cluster.is_empty() || (track == 0 && key) || time - self.cluster_time > 5000 {
            self.flush_cluster()?;
            self.cluster_time = time;
            if track == 0 && key {
                let at = self.out.stream_position()? - self.segment;
                let position = [uint(&[0xF7], 1), uint(&[0xF1], at)].concat();
                self.cues.extend(el(&[0xBB], &[uint(&[0xB3], time as u64), el(&[0xB7], &position)].concat()));
            }
            self.cluster = uint(&[0xE7], time as u64);
        }
        let relative = (time - self.cluster_time).clamp(-32768, 32767) as i16;
        let mut block = vec![0x81 + track as u8];
        block.extend(relative.to_be_bytes());
        block.push(if key { 0x80 } else { 0 });
        block.extend(frame);
        self.cluster.extend(el(&[0xA3], &block));
        self.end_ms = self.end_ms.max(time);
        Ok(())
    }

    fn flush_cluster(&mut self) -> Result<()> {
        if !self.cluster.is_empty() {
            self.out.write_all(&el(&[0x1F, 0x43, 0xB6, 0x75], &self.cluster))?;
            self.cluster.clear();
        }
        Ok(())
    }

    /// Writes the seek index and fills in the sizes and duration.
    pub fn finish(mut self) -> Result<()> {
        self.flush_cluster()?;
        let cues_at = self.out.stream_position()? - self.segment;
        self.out.write_all(&el(&CUES, &self.cues))?;
        let end = self.out.stream_position()?;
        self.out.seek(SeekFrom::Start(self.segment - 8))?;
        self.out.write_all(&((end - self.segment) | 1 << 56).to_be_bytes())?;
        let seek = [el(&[0x53, 0xAB], &CUES), uint(&[0x53, 0xAC], cues_at)].concat();
        self.out.write_all(&el(&[0x11, 0x4D, 0x9B, 0x74], &el(&[0x4D, 0xBB], &seek)))?;
        self.out.seek(SeekFrom::Start(self.duration_at))?;
        self.out.write_all(&(self.end_ms as f64).to_be_bytes())?;
        self.out.flush()
    }
}
