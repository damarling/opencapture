//! Repackages the finished MP4 as MKV without re-encoding.
use crate::mkv::Mkv;
use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::Path;

pub fn mp4_to_mkv(from: &Path, to: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let file = File::open(from)?;
    let size = file.metadata()?.len();
    let mut mp4 = mp4::Mp4Reader::read_header(BufReader::new(file), size)?;
    let (mut video, mut audio) = (None, None);
    for (&id, track) in mp4.tracks() {
        match track.track_type()? {
            mp4::TrackType::Video => video = Some((id, track.width() as u64, track.height() as u64,
                [&[0, 0, 0, 1], track.sequence_parameter_set()?, &[0, 0, 0, 1], track.picture_parameter_set()?].concat())),
            mp4::TrackType::Audio => audio = Some(id),
            _ => {}
        }
    }
    let (video_id, width, height, config) = video.ok_or("no video track")?;
    let aac: [u8; 2] = [0x11, 0x90]; // AAC-LC, 48 kHz, stereo, as recorded
    let mut out = Mkv::new(BufWriter::new(File::create(to)?), width, height, &config, audio.map(|_| &aac[..]), 0)
        .ok_or("could not create MKV")?;

    // List every sample by time, then write them interleaved.
    let mut order = Vec::new();
    for (track, id) in [(0, Some(video_id)), (1, audio)] {
        let Some(id) = id else { continue };
        let scale = mp4.tracks()[&id].timescale() as i64;
        for n in 1..=mp4.sample_count(id)? {
            if let Some(s) = mp4.read_sample(id, n)? {
                order.push((s.start_time as i64 * 1_000_000 / scale, track, id, n, s.rendering_offset as i64 * 1_000_000 / scale));
            }
        }
    }
    order.sort();
    for (decode_time, track, id, n, offset) in order {
        let Some(sample) = mp4.read_sample(id, n)? else { continue };
        let mut data = sample.bytes.to_vec();
        if track == 0 { // length prefixes to start codes
            let mut i = 0;
            while i + 4 <= data.len() {
                let len = u32::from_be_bytes(data[i..i + 4].try_into()?) as usize;
                data[i..i + 4].copy_from_slice(&[0, 0, 0, 1]);
                i += 4 + len;
            }
        }
        out.write(track, &data, decode_time + offset)?;
    }
    out.finish()?;
    Ok(())
}
