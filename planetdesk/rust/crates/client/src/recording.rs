//! Client-side session recording to an MP4 file.
//!
//! The host already sends encoded H.264 access units and 20 ms Opus packets.
//! Recording muxes those packets without re-encoding: the Annex-B NAL units
//! are length-prefixed for MP4 and written into `mdat`, then a `moov` with
//! `avc1` and `Opus` sample entries is appended when recording stops.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use planetdesk_core::frame::AUDIO_FLAG_OPUS;

const VIDEO_TIMESCALE: u64 = 90_000;
const AUDIO_TIMESCALE: u64 = 48_000;
const AUDIO_FRAME_SAMPLES: u64 = 960;

struct Sample {
    offset: u64,
    size: u32,
    pts: u64,
    key: bool,
}

struct Recorder {
    path: String,
    writer: BufWriter<File>,
    mdat_start: u64,
    pos: u64,
    started: Instant,
    base_arrival: Option<Instant>,
    base_host_pts: Option<u64>,
    last_video_ticks: Option<u64>,
    audio_started: bool,
    next_audio_pts: u64,
    width: u32,
    height: u32,
    sps: Vec<u8>,
    pps: Vec<u8>,
    audio_channels: u16,
    video: Vec<Sample>,
    audio: Vec<Sample>,
    silence: Vec<u8>,
}

impl Recorder {
    fn new(path: &str) -> Result<Self, String> {
        if let Some(parent) = Path::new(path).parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        let file = File::create(path).map_err(|e| e.to_string())?;
        let mut writer = BufWriter::with_capacity(1 << 20, file);
        let mut header = Vec::new();
        put_box(&mut header, b"ftyp", |b| {
            b.extend_from_slice(b"isom");
            b.extend_from_slice(&512u32.to_be_bytes());
            for brand in [b"isom", b"iso2", b"avc1", b"mp41"] {
                b.extend_from_slice(brand);
            }
        });
        // A 64-bit mdat header keeps recordings longer than 4 GiB valid.
        let mdat_start = header.len() as u64;
        header.extend_from_slice(&1u32.to_be_bytes());
        header.extend_from_slice(b"mdat");
        header.extend_from_slice(&0u64.to_be_bytes());
        writer
            .write_all(&header)
            .map_err(|e| format!("cannot write recording: {e}"))?;
        let pos = header.len() as u64;
        Ok(Self {
            path: path.to_string(),
            writer,
            mdat_start,
            pos,
            started: Instant::now(),
            base_arrival: None,
            base_host_pts: None,
            last_video_ticks: None,
            audio_started: false,
            next_audio_pts: 0,
            width: 1920,
            height: 1080,
            sps: Vec::new(),
            pps: Vec::new(),
            audio_channels: 0,
            video: Vec::new(),
            audio: Vec::new(),
            silence: opus_silence(),
        })
    }

    fn elapsed_secs(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    fn write_sample(&mut self, bytes: &[u8], pts: u64, key: bool) -> Result<Sample, String> {
        let offset = self.pos;
        self.writer
            .write_all(bytes)
            .map_err(|e| format!("recording write failed: {e}"))?;
        self.pos += bytes.len() as u64;
        Ok(Sample {
            offset,
            size: bytes.len() as u32,
            pts,
            key,
        })
    }

    fn push_video(
        &mut self,
        recv_at: Instant,
        host_ts: Option<u64>,
        key: bool,
        au: &[u8],
    ) -> Result<(), String> {
        let nals = crate::bitstream::nal_units(au);
        if self.base_arrival.is_none() {
            for nal in &nals {
                if nal.is_empty() {
                    continue;
                }
                match nal[0] & 0x1f {
                    7 => self.sps = nal.to_vec(),
                    8 => self.pps = nal.to_vec(),
                    _ => {}
                }
            }
            if !key {
                return Ok(());
            }
            if self.sps.is_empty() || self.pps.is_empty() {
                return Ok(());
            }
            if let Some((w, h)) = crate::bitstream::sps_dimensions(au) {
                if w >= 16 && h >= 16 {
                    self.width = w;
                    self.height = h;
                }
            }
            self.base_arrival = Some(recv_at);
            self.base_host_pts = host_ts;
            self.last_video_ticks = None;
        }

        // Parameter sets live in avcC; keep the samples themselves NAL-only.
        let mut sample = Vec::new();
        for nal in nals {
            if nal.is_empty() {
                continue;
            }
            let kind = nal[0] & 0x1f;
            if matches!(kind, 7 | 8 | 9) {
                continue;
            }
            sample.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            sample.extend_from_slice(nal);
        }
        if sample.is_empty() {
            return Ok(());
        }

        let base_arrival = self.base_arrival.unwrap_or(recv_at);
        let rel_us = match (host_ts, self.base_host_pts) {
            (Some(now), Some(base)) => now.saturating_sub(base),
            _ => recv_at
                .duration_since(base_arrival)
                .as_micros()
                .min(u64::MAX as u128) as u64,
        };
        let mut ticks = scale_ticks(rel_us, VIDEO_TIMESCALE);
        if let Some(last) = self.last_video_ticks {
            if ticks <= last {
                let host_clock = host_ts.is_some() && self.base_host_pts.is_some();
                ticks = last + if host_clock { 1 } else { 1_500 };
            }
        }
        let sample = self.write_sample(&sample, ticks, key)?;
        self.video.push(sample);
        self.last_video_ticks = Some(ticks);
        Ok(())
    }

    fn push_audio(&mut self, recv_at: Instant, body: &[u8]) -> Result<(), String> {
        if self.base_arrival.is_none() || body.len() < 9 {
            return Ok(());
        }
        let rate = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
        let channels = u16::from_le_bytes([body[4], body[5]]);
        let flags = u16::from_le_bytes([body[6], body[7]]);
        let payload = &body[8..];
        if flags & AUDIO_FLAG_OPUS == 0 || rate != 48_000 || payload.is_empty() {
            return Ok(());
        }
        if self.audio_channels == 0 {
            self.audio_channels = channels.max(1);
        }
        let arrival_ticks = self.arrival_ticks(recv_at, AUDIO_TIMESCALE);
        if !self.audio_started {
            let pad = (arrival_ticks + AUDIO_FRAME_SAMPLES / 2) / AUDIO_FRAME_SAMPLES;
            self.write_silence(pad)?;
            self.audio_started = true;
        } else if arrival_ticks > self.next_audio_pts + 4_800 {
            let pad = (arrival_ticks - self.next_audio_pts) / AUDIO_FRAME_SAMPLES;
            self.write_silence(pad)?;
        }
        let pts = self.next_audio_pts;
        let sample = self.write_sample(payload, pts, false)?;
        self.audio.push(sample);
        self.next_audio_pts += AUDIO_FRAME_SAMPLES;
        Ok(())
    }

    fn arrival_ticks(&self, recv_at: Instant, timescale: u64) -> u64 {
        let base = self.base_arrival.unwrap_or(recv_at);
        let us = recv_at.duration_since(base).as_micros().min(u64::MAX as u128) as u64;
        scale_ticks(us, timescale)
    }

    fn write_silence(&mut self, packets: u64) -> Result<(), String> {
        if packets == 0 {
            return Ok(());
        }
        let silence = self.silence.clone();
        for _ in 0..packets {
            let pts = self.next_audio_pts;
            let sample = self.write_sample(&silence, pts, false)?;
            self.audio.push(sample);
            self.next_audio_pts += AUDIO_FRAME_SAMPLES;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<String, String> {
        if self.video.is_empty() {
            drop(self.writer);
            let _ = std::fs::remove_file(&self.path);
            return Err("no video frames were captured".into());
        }
        let video_duration = track_duration(&self.video, 1_500);
        let has_audio = !self.audio.is_empty();
        let audio_duration = if has_audio {
            track_duration(&self.audio, AUDIO_FRAME_SAMPLES)
        } else {
            0
        };
        let video_ms = to_millis(video_duration, VIDEO_TIMESCALE);
        let audio_ms = to_millis(audio_duration, AUDIO_TIMESCALE);
        let movie_ms = video_ms.max(audio_ms).max(1);
        let moov = build_moov(
            &self.video,
            &self.audio,
            &self.sps,
            &self.pps,
            self.width,
            self.height,
            self.audio_channels.max(1),
            movie_ms,
            video_duration,
            audio_duration,
        );

        self.writer.flush().map_err(|e| e.to_string())?;
        let mdat_size = self.pos - self.mdat_start;
        self.writer
            .seek(SeekFrom::Start(self.mdat_start + 8))
            .map_err(|e| e.to_string())?;
        self.writer
            .write_all(&mdat_size.to_be_bytes())
            .map_err(|e| e.to_string())?;
        self.writer
            .seek(SeekFrom::Start(self.pos))
            .map_err(|e| e.to_string())?;
        self.writer.write_all(&moov).map_err(|e| e.to_string())?;
        self.writer.flush().map_err(|e| e.to_string())?;
        Ok(self.path)
    }
}

fn opus_silence() -> Vec<u8> {
    let generated = (|| -> Option<Vec<u8>> {
        let mut encoder =
            opus::Encoder::new(48_000, opus::Channels::Stereo, opus::Application::Audio).ok()?;
        let pcm = vec![0i16; 960 * 2];
        let mut packet = vec![0u8; 4_000];
        let len = encoder.encode(&pcm, &mut packet).ok()?;
        packet.truncate(len);
        Some(packet)
    })();
    generated.unwrap_or_else(|| vec![0xFC])
}

fn scale_ticks(us: u64, timescale: u64) -> u64 {
    ((us as u128 * timescale as u128 + 500_000) / 1_000_000) as u64
}

fn to_millis(ticks: u64, timescale: u64) -> u64 {
    (ticks as u128 * 1000 + timescale as u128 / 2) as u64 / timescale
}

fn track_duration(samples: &[Sample], default_delta: u64) -> u64 {
    let Some(last) = samples.last() else {
        return 0;
    };
    let delta = if samples.len() > 1 {
        last.pts
            .saturating_sub(samples[samples.len() - 2].pts)
            .max(1)
    } else {
        default_delta
    };
    last.pts + delta
}

struct RecordingState {
    recorder: Option<Recorder>,
    path: String,
    error: String,
}

/// Cloneable handle onto the one recording owned by a session.
pub struct Recording {
    state: Mutex<RecordingState>,
    active: AtomicBool,
}

pub type RecorderHandle = Arc<Recording>;

pub struct RecordingStatus {
    pub active: bool,
    pub path: String,
    pub error: String,
    pub elapsed_secs: f64,
}

impl Recording {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(RecordingState {
                recorder: None,
                path: String::new(),
                error: String::new(),
            }),
            active: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RecordingState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub fn start(&self, path: String) -> Result<(), String> {
        if self.active() {
            self.lock().error = "recording is already running".into();
            return Err("recording is already running".into());
        }
        let recorder = match Recorder::new(&path) {
            Ok(recorder) => recorder,
            Err(error) => {
                self.lock().error = error.clone();
                return Err(error);
            }
        };
        let mut state = self.lock();
        if state.recorder.is_some() {
            state.error = "recording is already running".into();
            return Err("recording is already running".into());
        }
        state.recorder = Some(recorder);
        state.path = path;
        state.error.clear();
        self.active.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub fn stop(&self) -> Result<Option<String>, String> {
        self.active.store(false, Ordering::Relaxed);
        let mut state = self.lock();
        let Some(recorder) = state.recorder.take() else {
            return Ok(None);
        };
        match recorder.finish() {
            Ok(path) => {
                state.path = path.clone();
                state.error.clear();
                Ok(Some(path))
            }
            Err(error) => {
                state.error = error.clone();
                Err(error)
            }
        }
    }

    pub fn push_video(
        &self,
        recv_at: Instant,
        host_ts: Option<u64>,
        key: bool,
        au: &[u8],
    ) {
        if !self.active() {
            return;
        }
        let mut state = self.lock();
        let result = match state.recorder.as_mut() {
            Some(recorder) => recorder.push_video(recv_at, host_ts, key, au),
            None => Ok(()),
        };
        if let Err(error) = result {
            state.recorder = None;
            state.error = error;
            self.active.store(false, Ordering::Relaxed);
        }
    }

    pub fn push_audio(&self, recv_at: Instant, body: &[u8]) {
        if !self.active() {
            return;
        }
        let mut state = self.lock();
        let result = match state.recorder.as_mut() {
            Some(recorder) => recorder.push_audio(recv_at, body),
            None => Ok(()),
        };
        if let Err(error) = result {
            state.recorder = None;
            state.error = error;
            self.active.store(false, Ordering::Relaxed);
        }
    }

    pub fn status(&self) -> RecordingStatus {
        let active = self.active();
        let state = self.lock();
        let elapsed_secs = if active {
            state
                .recorder
                .as_ref()
                .map(|recorder| recorder.elapsed_secs())
                .unwrap_or(0.0)
        } else {
            0.0
        };
        RecordingStatus {
            active,
            path: state.path.clone(),
            error: state.error.clone(),
            elapsed_secs,
        }
    }
}

fn put_box(out: &mut Vec<u8>, kind: &[u8; 4], body: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(kind);
    body(out);
    let size = (out.len() - start) as u32;
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
}

fn put_full_box(
    out: &mut Vec<u8>,
    kind: &[u8; 4],
    version: u8,
    flags: u32,
    body: impl FnOnce(&mut Vec<u8>),
) {
    put_box(out, kind, |b| {
        b.push(version);
        let f = flags.to_be_bytes();
        b.extend_from_slice(&f[1..]);
        body(b);
    });
}

fn build_moov(
    video: &[Sample],
    audio: &[Sample],
    sps: &[u8],
    pps: &[u8],
    width: u32,
    height: u32,
    channels: u16,
    movie_ms: u64,
    video_duration: u64,
    audio_duration: u64,
) -> Vec<u8> {
    let mut moov = Vec::new();
    put_box(&mut moov, b"moov", |m| {
        put_full_box(m, b"mvhd", 0, 0, |b| {
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(&1000u32.to_be_bytes());
            b.extend_from_slice(&(movie_ms.min(u32::MAX as u64) as u32).to_be_bytes());
            b.extend_from_slice(&0x00010000u32.to_be_bytes());
            b.extend_from_slice(&0x0100u16.to_be_bytes());
            b.extend_from_slice(&[0u8; 10]);
            put_matrix(b);
            b.extend_from_slice(&[0u8; 24]);
            let next = if audio.is_empty() { 2u32 } else { 3u32 };
            b.extend_from_slice(&next.to_be_bytes());
        });

        put_box(m, b"trak", |t| {
            put_tkhd(t, 1, movie_ms, width, height, 0);
            put_box(t, b"mdia", |mdia| {
                put_mdhd(mdia, VIDEO_TIMESCALE as u32, video_duration);
                put_hdlr(mdia, b"vide", b"VideoHandler\0");
                put_box(mdia, b"minf", |minf| {
                    put_full_box(minf, b"vmhd", 0, 1, |b| {
                        b.extend_from_slice(&[0u8; 8]);
                    });
                    put_dinf(minf);
                    put_box(minf, b"stbl", |stbl| {
                        put_video_stsd(stbl, sps, pps, width, height);
                        put_sample_tables(stbl, video, 1_500, true);
                    });
                });
            });
        });

        if !audio.is_empty() {
            put_box(m, b"trak", |t| {
                put_tkhd(t, 2, movie_ms, 0, 0, 0x0100);
                put_box(t, b"mdia", |mdia| {
                    put_mdhd(mdia, AUDIO_TIMESCALE as u32, audio_duration);
                    put_hdlr(mdia, b"soun", b"SoundHandler\0");
                    put_box(mdia, b"minf", |minf| {
                        put_full_box(minf, b"smhd", 0, 0, |b| {
                            b.extend_from_slice(&[0u8; 4]);
                        });
                        put_dinf(minf);
                        put_box(minf, b"stbl", |stbl| {
                            put_audio_stsd(stbl, channels);
                            put_sample_tables(stbl, audio, AUDIO_FRAME_SAMPLES, false);
                        });
                    });
                });
            });
        }
    });
    moov
}

fn put_matrix(out: &mut Vec<u8>) {
    for value in [
        0x00010000u32,
        0,
        0,
        0,
        0x00010000,
        0,
        0,
        0,
        0x40000000,
    ] {
        out.extend_from_slice(&value.to_be_bytes());
    }
}

fn put_tkhd(out: &mut Vec<u8>, track_id: u32, duration_ms: u64, width: u32, height: u32, volume: u16) {
    put_full_box(out, b"tkhd", 0, 7, |b| {
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&track_id.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&(duration_ms.min(u32::MAX as u64) as u32).to_be_bytes());
        b.extend_from_slice(&[0u8; 8]);
        b.extend_from_slice(&0i16.to_be_bytes());
        b.extend_from_slice(&0i16.to_be_bytes());
        b.extend_from_slice(&volume.to_be_bytes());
        b.extend_from_slice(&0u16.to_be_bytes());
        put_matrix(b);
        let w = (width.min(65_535) as u32) << 16;
        let h = (height.min(65_535) as u32) << 16;
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
    });
}

fn put_mdhd(out: &mut Vec<u8>, timescale: u32, duration: u64) {
    put_full_box(out, b"mdhd", 0, 0, |b| {
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&timescale.to_be_bytes());
        b.extend_from_slice(&(duration.min(u32::MAX as u64) as u32).to_be_bytes());
        b.extend_from_slice(&0x55C4u16.to_be_bytes());
        b.extend_from_slice(&0u16.to_be_bytes());
    });
}

fn put_hdlr(out: &mut Vec<u8>, handler: &[u8; 4], name: &[u8]) {
    put_full_box(out, b"hdlr", 0, 0, |b| {
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(handler);
        b.extend_from_slice(&[0u8; 12]);
        b.extend_from_slice(name);
    });
}

fn put_dinf(out: &mut Vec<u8>) {
    put_box(out, b"dinf", |d| {
        put_full_box(d, b"dref", 0, 0, |r| {
            r.extend_from_slice(&1u32.to_be_bytes());
            put_full_box(r, b"url ", 0, 1, |_| {});
        });
    });
}

fn put_video_stsd(out: &mut Vec<u8>, sps: &[u8], pps: &[u8], width: u32, height: u32) {
    put_full_box(out, b"stsd", 0, 0, |s| {
        s.extend_from_slice(&1u32.to_be_bytes());
        put_box(s, b"avc1", |v| {
            v.extend_from_slice(&[0u8; 6]);
            v.extend_from_slice(&1u16.to_be_bytes());
            v.extend_from_slice(&[0u8; 16]);
            v.extend_from_slice(&(width.min(65_535) as u16).to_be_bytes());
            v.extend_from_slice(&(height.min(65_535) as u16).to_be_bytes());
            v.extend_from_slice(&0x00480000u32.to_be_bytes());
            v.extend_from_slice(&0x00480000u32.to_be_bytes());
            v.extend_from_slice(&0u32.to_be_bytes());
            v.extend_from_slice(&1u16.to_be_bytes());
            v.extend_from_slice(&[0u8; 32]);
            v.extend_from_slice(&0x0018u16.to_be_bytes());
            v.extend_from_slice(&0xFFFFu16.to_be_bytes());
            put_box(v, b"avcC", |c| {
                let profile = sps.get(1).copied().unwrap_or(66);
                c.push(1);
                c.push(profile);
                c.push(sps.get(2).copied().unwrap_or(0));
                c.push(sps.get(3).copied().unwrap_or(31));
                c.push(0xFF);
                c.push(0xE1);
                c.extend_from_slice(&(sps.len() as u16).to_be_bytes());
                c.extend_from_slice(sps);
                c.push(1);
                c.extend_from_slice(&(pps.len() as u16).to_be_bytes());
                c.extend_from_slice(pps);
                if matches!(profile, 100 | 110 | 122 | 144) {
                    // 4:2:0, 8-bit; libx264 at these profiles is always that.
                    c.extend_from_slice(&[0xFD, 0xF8, 0xF8, 0x00]);
                }
            });
        });
    });
}

fn put_audio_stsd(out: &mut Vec<u8>, channels: u16) {
    put_full_box(out, b"stsd", 0, 0, |s| {
        s.extend_from_slice(&1u32.to_be_bytes());
        put_box(s, b"Opus", |o| {
            o.extend_from_slice(&[0u8; 6]);
            o.extend_from_slice(&1u16.to_be_bytes());
            o.extend_from_slice(&[0u8; 8]);
            o.extend_from_slice(&channels.to_be_bytes());
            o.extend_from_slice(&16u16.to_be_bytes());
            o.extend_from_slice(&0u16.to_be_bytes());
            o.extend_from_slice(&0u16.to_be_bytes());
            o.extend_from_slice(&(48_000u32 << 16).to_be_bytes());
            put_box(o, b"dOps", |d| {
                d.push(0);
                d.push(channels.min(255) as u8);
                d.extend_from_slice(&0u16.to_be_bytes());
                d.extend_from_slice(&48_000u32.to_be_bytes());
                d.extend_from_slice(&0i16.to_be_bytes());
                d.push(0);
            });
        });
    });
}

fn stts_entries(samples: &[Sample], default_delta: u64) -> Vec<(u32, u32)> {
    let mut entries: Vec<(u32, u32)> = Vec::new();
    if samples.is_empty() {
        return entries;
    }
    let last_delta = if samples.len() > 1 {
        samples[samples.len() - 1]
            .pts
            .saturating_sub(samples[samples.len() - 2].pts)
            .max(1)
    } else {
        default_delta
    };
    for (i, sample) in samples.iter().enumerate() {
        let delta = if i + 1 < samples.len() {
            samples[i + 1].pts.saturating_sub(sample.pts).max(1)
        } else {
            last_delta
        };
        let delta = delta.min(u32::MAX as u64) as u32;
        if let Some(last) = entries.last_mut() {
            if last.1 == delta {
                last.0 = last.0.saturating_add(1);
                continue;
            }
        }
        entries.push((1, delta));
    }
    entries
}

fn put_sample_tables(
    out: &mut Vec<u8>,
    samples: &[Sample],
    default_delta: u64,
    keyframes: bool,
) {
    let entries = stts_entries(samples, default_delta);
    put_full_box(out, b"stts", 0, 0, |b| {
        b.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        for (count, delta) in &entries {
            b.extend_from_slice(&count.to_be_bytes());
            b.extend_from_slice(&delta.to_be_bytes());
        }
    });
    if keyframes {
        let keys: Vec<u32> = samples
            .iter()
            .enumerate()
            .filter(|(_, sample)| sample.key)
            .map(|(index, _)| (index + 1) as u32)
            .collect();
        put_full_box(out, b"stss", 0, 0, |b| {
            b.extend_from_slice(&(keys.len() as u32).to_be_bytes());
            for key in keys {
                b.extend_from_slice(&key.to_be_bytes());
            }
        });
    }
    put_full_box(out, b"stsc", 0, 0, |b| {
        b.extend_from_slice(&1u32.to_be_bytes());
        b.extend_from_slice(&1u32.to_be_bytes());
        b.extend_from_slice(&1u32.to_be_bytes());
        b.extend_from_slice(&1u32.to_be_bytes());
    });
    put_full_box(out, b"stsz", 0, 0, |b| {
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&(samples.len() as u32).to_be_bytes());
        for sample in samples {
            b.extend_from_slice(&sample.size.to_be_bytes());
        }
    });
    let wide = samples.iter().any(|sample| sample.offset > u32::MAX as u64);
    if wide {
        put_full_box(out, b"co64", 0, 0, |b| {
            b.extend_from_slice(&(samples.len() as u32).to_be_bytes());
            for sample in samples {
                b.extend_from_slice(&sample.offset.to_be_bytes());
            }
        });
    } else {
        put_full_box(out, b"stco", 0, 0, |b| {
            b.extend_from_slice(&(samples.len() as u32).to_be_bytes());
            for sample in samples {
                b.extend_from_slice(&(sample.offset as u32).to_be_bytes());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus::{Application, Channels, Encoder};
    use std::time::Duration;

    fn sps(width: u32, height: u32) -> Vec<u8> {
        let mut w = Writer::default();
        w.bits(66, 8);
        w.bits(0, 8);
        w.bits(31, 8);
        w.ue(0);
        w.ue(0);
        w.ue(2);
        w.ue(1);
        w.bit(0);
        let mbs_w = width.div_ceil(16);
        let mbs_h = height.div_ceil(16);
        w.ue(mbs_w - 1);
        w.ue(mbs_h - 1);
        w.bit(1);
        w.bit(1);
        let crop_right = mbs_w * 16 - width;
        let crop_bottom = mbs_h * 16 - height;
        if crop_right > 0 || crop_bottom > 0 {
            w.bit(1);
            w.ue(0);
            w.ue(crop_right / 2);
            w.ue(0);
            w.ue(crop_bottom / 2);
        } else {
            w.bit(0);
        }
        w.bit(0);
        w.bit(1);
        while !w.bit.is_multiple_of(8) {
            w.bit(0);
        }
        let mut nal = vec![0x67];
        nal.extend_from_slice(&w.bytes);
        nal
    }

    #[derive(Default)]
    struct Writer {
        bytes: Vec<u8>,
        bit: usize,
    }

    impl Writer {
        fn bit(&mut self, value: u32) {
            if self.bit.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if value & 1 != 0 {
                let last = self.bytes.len() - 1;
                self.bytes[last] |= 1 << (7 - self.bit % 8);
            }
            self.bit += 1;
        }

        fn bits(&mut self, value: u32, count: u32) {
            for i in (0..count).rev() {
                self.bit((value >> i) & 1);
            }
        }

        fn ue(&mut self, value: u32) {
            let code = value + 1;
            let len = 32 - code.leading_zeros();
            for _ in 1..len {
                self.bit(0);
            }
            self.bits(code, len);
        }
    }

    fn annex_b(nal: &[u8]) -> Vec<u8> {
        let mut out = vec![0, 0, 0, 1];
        out.extend_from_slice(nal);
        out
    }

    fn access_unit(key: bool) -> Vec<u8> {
        let mut au = annex_b(&sps(1920, 1080));
        au.extend_from_slice(&annex_b(&[0x68, 0xee, 0x3c, 0x80]));
        if key {
            au.extend_from_slice(&annex_b(&[0x65, 0x88, 0x84, 0x21, 0xa0]));
        } else {
            au.extend_from_slice(&annex_b(&[0x41, 0x9a, 0x24, 0x6c]));
        }
        au
    }

    fn opus_body() -> Vec<u8> {
        let mut encoder = Encoder::new(48_000, Channels::Stereo, Application::Audio).unwrap();
        let pcm: Vec<i16> = (0..960 * 2)
            .map(|i| ((i as f32 * 0.01).sin() * 4_000.0) as i16)
            .collect();
        let mut packet = vec![0u8; 4_000];
        let len = encoder.encode(&pcm, &mut packet).unwrap();
        let mut body = Vec::new();
        body.extend_from_slice(&48_000u32.to_le_bytes());
        body.extend_from_slice(&2u16.to_le_bytes());
        body.extend_from_slice(&AUDIO_FLAG_OPUS.to_le_bytes());
        body.extend_from_slice(&packet[..len]);
        body
    }

    fn temp_path(tag: &str) -> String {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "planetdesk-record-{tag}-{}-{}.mp4",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn muxes_h264_and_opus_into_valid_boxes() {
        let path = temp_path("valid");
        let mut recorder = Recorder::new(&path).unwrap();
        let start = Instant::now();
        recorder
            .push_video(start, Some(1_000_000), true, &access_unit(true))
            .unwrap();
        recorder
            .push_video(
                start + Duration::from_millis(16),
                Some(1_016_000),
                false,
                &access_unit(false),
            )
            .unwrap();
        let audio = opus_body();
        recorder
            .push_audio(start + Duration::from_millis(20), &audio)
            .unwrap();
        recorder
            .push_audio(start + Duration::from_millis(40), &audio)
            .unwrap();
        let written = recorder.finish().unwrap();
        let bytes = std::fs::read(&written).unwrap();
        let _ = std::fs::remove_file(&written);

        let boxes = top_level_boxes(&bytes);
        assert!(boxes.iter().any(|(kind, _)| kind == b"ftyp"));
        assert!(boxes.iter().any(|(kind, _)| kind == b"mdat"));
        assert!(boxes.iter().any(|(kind, _)| kind == b"moov"));
        assert!(find(&bytes, b"avcC").is_some());
        assert!(find(&bytes, b"avc1").is_some());
        assert!(find(&bytes, b"Opus").is_some());
        assert!(find(&bytes, b"dOps").is_some());
        assert!(find(&bytes, b"stss").is_some());
    }

    #[test]
    fn stops_waiting_for_an_idr_and_removes_empty_files() {
        let path = temp_path("empty");
        let mut recorder = Recorder::new(&path).unwrap();
        recorder
            .push_video(Instant::now(), Some(0), false, &access_unit(false))
            .unwrap();
        assert!(recorder.finish().is_err());
        assert!(!Path::new(&path).exists());
    }

    fn top_level_boxes(bytes: &[u8]) -> Vec<([u8; 4], u64)> {
        let mut out = Vec::new();
        let mut cursor = 0usize;
        while cursor + 8 <= bytes.len() {
            let size32 = u32::from_be_bytes(bytes[cursor..cursor + 4].try_into().unwrap());
            let kind: [u8; 4] = bytes[cursor + 4..cursor + 8].try_into().unwrap();
            let (size, header) = if size32 == 1 {
                let large =
                    u64::from_be_bytes(bytes[cursor + 8..cursor + 16].try_into().unwrap());
                (large, 16u64)
            } else {
                (size32 as u64, 8u64)
            };
            assert!(size >= header);
            assert!(cursor + size as usize <= bytes.len());
            out.push((kind, size));
            cursor += size as usize;
        }
        assert_eq!(cursor, bytes.len());
        out
    }

    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }
}
