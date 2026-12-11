//! Plays the host's system audio on this PC's default output device.
//!
//! The network thread pushes decoded chunks through the client's audio sink
//! into a small FIFO; the cpal callback drains it. The FIFO is capped so a
//! stall never builds up delay: the oldest samples are dropped instead.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use tracing::{info, warn};

/// Muting is per app, not per session: the checkbox and every session share it.
static MUTED: AtomicBool = AtomicBool::new(false);

pub fn set_muted(muted: bool) {
    MUTED.store(muted, Ordering::Relaxed);
}

pub fn muted() -> bool {
    MUTED.load(Ordering::Relaxed)
}

struct Fifo {
    samples: VecDeque<f32>,
    /// Output format, filled once the stream opens.
    out_rate: u32,
    out_channels: u16,
    /// Fractional read position for the (rare) rate conversion.
    phase: f64,
    primed: bool,
}

/// Keeps the cpal stream alive; dropping it stops playback.
pub struct Player {
    _stream: cpal::Stream,
}

impl Player {
    /// Opens audio output the first time a session starts. cpal streams are
    /// not Send, so a parked thread owns it for the app's lifetime.
    pub fn start_once() {
        static STARTED: std::sync::Once = std::sync::Once::new();
        STARTED.call_once(|| {
            let _ = std::thread::Builder::new()
                .name("pd-audio-out".into())
                .spawn(|| {
                    if let Some(_player) = Player::start() {
                        loop {
                            std::thread::park();
                        }
                    }
                });
        });
    }

    /// Opens the default output and registers the client audio sink.
    /// Returns None (and logs) when the PC has no usable output device.
    pub fn start() -> Option<Self> {
        let host = cpal::default_host();
        let device = host.default_output_device()?;
        let config = match device.default_output_config() {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "no audio output config");
                return None;
            }
        };
        let out_rate = config.sample_rate().0;
        let out_channels = config.channels();
        let fifo = Arc::new(Mutex::new(Fifo {
            samples: VecDeque::new(),
            out_rate,
            out_channels,
            phase: 0.0,
            primed: false,
        }));

        let sink_fifo = fifo.clone();
        planetdesk_client::set_audio_sink(Some(Arc::new(move |pcm: &[i16], rate, channels| {
            if muted() || channels == 0 || rate == 0 {
                return;
            }
            let mut f = sink_fifo.lock().unwrap_or_else(|e| e.into_inner());
            push(&mut f, pcm, rate, channels);
        })));

        let read_fifo = fifo.clone();
        let err = |e| warn!(error = %e, "audio output error");
        let stream_config: cpal::StreamConfig = config.clone().into();
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => device.build_output_stream(
                &stream_config,
                move |out: &mut [f32], _| fill(&read_fifo, out, |s| s),
                err,
                None,
            ),
            cpal::SampleFormat::I16 => device.build_output_stream(
                &stream_config,
                move |out: &mut [i16], _| fill(&read_fifo, out, |s| (s * 32767.0) as i16),
                err,
                None,
            ),
            cpal::SampleFormat::U16 => device.build_output_stream(
                &stream_config,
                move |out: &mut [u16], _| {
                    fill(&read_fifo, out, |s| ((s * 32767.0) as i32 + 32768) as u16)
                },
                err,
                None,
            ),
            other => {
                warn!(format = ?other, "unsupported audio output format");
                planetdesk_client::set_audio_sink(None);
                return None;
            }
        };
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                warn!(error = %e, "audio output stream failed");
                planetdesk_client::set_audio_sink(None);
                return None;
            }
        };
        if let Err(e) = stream.play() {
            warn!(error = %e, "audio output play failed");
            planetdesk_client::set_audio_sink(None);
            return None;
        }
        info!(
            rate = out_rate,
            channels = out_channels,
            "remote audio playback ready"
        );
        Some(Self { _stream: stream })
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        planetdesk_client::set_audio_sink(None);
    }
}

/// Converts one host chunk to the output layout and appends it.
fn push(f: &mut Fifo, pcm: &[i16], rate: u32, channels: u16) {
    let in_ch = channels as usize;
    let out_ch = f.out_channels.max(1) as usize;
    let frames = pcm.len() / in_ch;
    let step = rate as f64 / f.out_rate.max(1) as f64;
    let mut pos = f.phase;
    while (pos as usize) < frames {
        let i = pos as usize * in_ch;
        for c in 0..out_ch {
            // Mono out: average; more outputs than inputs: repeat the last.
            let s = if out_ch == 1 && in_ch > 1 {
                pcm[i..i + in_ch].iter().map(|v| *v as f32).sum::<f32>() / in_ch as f32
            } else {
                pcm[i + c.min(in_ch - 1)] as f32
            };
            f.samples.push_back(s / 32768.0);
        }
        pos += step;
    }
    f.phase = pos - frames as f64;
    // Cap at ~150 ms so latency stays low after a hiccup.
    let cap = (f.out_rate as usize * out_ch * 150) / 1000;
    while f.samples.len() > cap {
        f.samples.pop_front();
    }
}

fn fill<T: Copy + Default>(fifo: &Arc<Mutex<Fifo>>, out: &mut [T], conv: impl Fn(f32) -> T) {
    let mut f = fifo.lock().unwrap_or_else(|e| e.into_inner());
    // Wait for ~40 ms of audio before starting so small jitter does not crackle.
    let prime = (f.out_rate as usize * f.out_channels as usize * 40) / 1000;
    if !f.primed && f.samples.len() < prime {
        out.fill(conv(0.0));
        return;
    }
    f.primed = true;
    for slot in out.iter_mut() {
        match f.samples.pop_front() {
            Some(s) => *slot = conv(s.clamp(-1.0, 1.0)),
            None => {
                // Underrun: go silent and re-prime.
                *slot = conv(0.0);
                f.primed = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fifo(rate: u32, ch: u16) -> Fifo {
        Fifo {
            samples: VecDeque::new(),
            out_rate: rate,
            out_channels: ch,
            phase: 0.0,
            primed: false,
        }
    }

    #[test]
    fn same_format_passes_through() {
        let mut f = fifo(48_000, 2);
        push(&mut f, &[16384, -16384, 0, 0], 48_000, 2);
        assert_eq!(f.samples.len(), 4);
        assert!((f.samples[0] - 0.5).abs() < 1e-3);
    }

    #[test]
    fn resamples_48k_to_96k() {
        let mut f = fifo(96_000, 2);
        push(&mut f, &[0i16; 960 * 2], 48_000, 2);
        assert_eq!(f.samples.len(), 1920 * 2);
    }

    #[test]
    fn caps_latency() {
        let mut f = fifo(48_000, 2);
        for _ in 0..50 {
            push(&mut f, &[0i16; 960 * 2], 48_000, 2);
        }
        assert!(f.samples.len() <= 48_000 * 2 * 150 / 1000);
    }
}
