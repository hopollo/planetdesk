//! System audio capture (WASAPI loopback) so the controller can hear the host.
//!
//! Shared-mode loopback on the default render endpoint, converted to
//! interleaved 16-bit PCM at the endpoint's own rate. Encoding and transport
//! live in the session layer; this module only produces PCM chunks.

use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use std::time::Duration;

/// What the endpoint is actually delivering.
#[derive(Debug, Clone, Copy)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits: u16,
    pub float: bool,
}

impl AudioFormat {
    pub fn bytes_per_frame(&self) -> usize {
        self.channels as usize * (self.bits as usize / 8)
    }
}

/// Starts loopback capture on a background thread.
///
/// Returns once the format is known, or with the WASAPI error. Chunks are
/// ~20 ms of interleaved i16 and are dropped (never queued) when the session
/// cannot keep up, so audio latency never grows without bound.
pub fn start(tx: SyncSender<Vec<i16>>, stop: Arc<AtomicBool>) -> Result<AudioFormat> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<AudioFormat, String>>();
    std::thread::Builder::new()
        .name("pd-audio".into())
        .spawn(move || {
            if let Err(e) = imp::capture(tx, stop, ready_tx.clone()) {
                let _ = ready_tx.send(Err(format!("{e:#}")));
            }
        })?;
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(f)) => Ok(f),
        Ok(Err(e)) => Err(anyhow::anyhow!(e)),
        Err(e) => Err(anyhow::anyhow!("audio init timed out: {e}")),
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use anyhow::bail;
    use windows::Win32::Media::Audio::{
        IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED,
    };

    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
    const BUFFER_DURATION_100NS: i64 = 2_000_000; // 200 ms

    pub fn capture(
        tx: SyncSender<Vec<i16>>,
        stop: Arc<AtomicBool>,
        ready: std::sync::mpsc::Sender<Result<AudioFormat, String>>,
    ) -> Result<()> {
        // This thread owns the COM apartment for the whole capture lifetime.
        let co_init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if co_init.is_err() && co_init != windows::Win32::Foundation::RPC_E_CHANGED_MODE {
            bail!("CoInitializeEx failed: {co_init:?}");
        }
        let result = run(tx, stop, ready);
        unsafe { CoUninitialize() };
        result
    }

    fn run(
        tx: SyncSender<Vec<i16>>,
        stop: Arc<AtomicBool>,
        ready: std::sync::mpsc::Sender<Result<AudioFormat, String>>,
    ) -> Result<()> {
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(
                windows::Win32::Media::Audio::eRender,
                windows::Win32::Media::Audio::eConsole,
            )?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

            let mix = client.GetMixFormat()?;
            // WAVEFORMATEX is packed, so copy it out before touching fields.
            let format: WAVEFORMATEX = std::ptr::read_unaligned(mix);
            let (sample_rate, channels, bits, float) = (
                format.nSamplesPerSec,
                format.nChannels,
                format.wBitsPerSample,
                format.wFormatTag == WAVE_FORMAT_IEEE_FLOAT
                    || (format.wFormatTag == WAVE_FORMAT_EXTENSIBLE
                        && format.wBitsPerSample == 32
                        && format.nChannels > 0
                        && format.wBitsPerSample == 32),
            );
            let info = AudioFormat {
                sample_rate,
                channels,
                bits,
                float,
            };
            if channels == 0 || bits == 0 {
                CoTaskMemFree(Some(mix as *const _));
                let (tag, ch, rate, b) = (
                    format.wFormatTag,
                    format.nChannels,
                    format.nSamplesPerSec,
                    format.wBitsPerSample,
                );
                let _ = ready.send(Err(format!(
                    "unusable mix format: tag={} channels={} rate={} bits={}",
                    tag, ch, rate, b
                )));
                return Ok(());
            }

            let init = client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK,
                    BUFFER_DURATION_100NS,
                    0,
                    mix,
                    None,
                )
                .and_then(|_| Ok(()));
            CoTaskMemFree(Some(mix as *const _));
            match init {
                Ok(()) => {}
                Err(e) => {
                    let _ = ready.send(Err(format!("IAudioClient::Initialize failed: {e}")));
                    return Ok(());
                }
            }
            let capture: IAudioCaptureClient = client.GetService()?;
            let _ = ready.send(Ok(info));
            client.Start()?;

            tracing::info!(sample_rate, channels, bits, float, "audio loopback started");

            let bytes_per_frame = info.bytes_per_frame();
            let mut scratch: Vec<u8> = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                // Loopback only produces data while something is playing.
                let mut packet = match capture.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(e) => {
                        tracing::warn!(error = %e, "GetNextPacketSize failed");
                        break;
                    }
                };
                if packet == 0 {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                while packet > 0 {
                    let mut data: *mut u8 = std::ptr::null_mut();
                    let mut frames: u32 = 0;
                    let mut flags: u32 = 0;
                    if let Err(e) =
                        capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    {
                        tracing::warn!(error = %e, "GetBuffer failed");
                        break;
                    }
                    if frames > 0 && !data.is_null() {
                        let bytes = frames as usize * bytes_per_frame;
                        scratch.clear();
                        scratch.extend_from_slice(std::slice::from_raw_parts(data, bytes));
                        let pcm = to_i16(&scratch, info);
                        if tx.try_send(pcm).is_err() {
                            // Consumer is behind; dropping is better than lagging.
                        }
                    }
                    let _ = capture.ReleaseBuffer(frames);
                    packet = capture.GetNextPacketSize().unwrap_or(0);
                }
            }
            let _ = client.Stop();
            Ok(())
        }
    }

    /// Converts the endpoint mix format to interleaved i16.
    fn to_i16(bytes: &[u8], info: AudioFormat) -> Vec<i16> {
        if info.float && info.bits == 32 {
            bytes
                .chunks_exact(4)
                .map(|c| {
                    let f = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    (f.clamp(-1.0, 1.0) * 32767.0) as i16
                })
                .collect()
        } else if info.bits == 16 {
            bytes
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]))
                .collect()
        } else if info.bits == 32 {
            // 32-bit int PCM in the low bits of the sample.
            bytes
                .chunks_exact(4)
                .map(|c| (i32::from_le_bytes([c[0], c[1], c[2], c[3]]) >> 16) as i16)
                .collect()
        } else {
            Vec::new()
        }
    }
}

/// Non-Windows hosts have no loopback capture yet.
#[cfg(not(windows))]
pub fn start(_tx: SyncSender<Vec<i16>>, _stop: Arc<AtomicBool>) -> Result<AudioFormat> {
    Err(anyhow::anyhow!(
        "audio capture is only implemented on Windows"
    ))
}
