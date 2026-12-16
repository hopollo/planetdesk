//! Controller microphone played into a virtual Windows microphone.
//!
//! Windows only loads signed audio drivers, so PlanetDesk does not ship its
//! own virtual mic. It plays the controller's voice into VB-CABLE's
//! "CABLE Input" render endpoint; apps then pick "CABLE Output" as their
//! microphone. Packets are 20 ms, 48 kHz mono Opus (`MicAudio`).

use anyhow::Result;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::time::Duration;

/// Rate and frame size of every `MicAudio` packet.
pub const RATE: u32 = 48_000;
pub const FRAME: usize = 960;

/// Most audio kept waiting for the device. Anything older is dropped so a
/// network burst never turns into a growing voice delay.
const MAX_QUEUE: usize = FRAME * 8; // 160 ms

/// Shown on the controller when VB-CABLE is missing.
pub const MISSING: &str =
    "VB-CABLE is not installed on this PC. Install it from vb-audio.com/Cable, then try again.";

/// A running playback thread. Dropping it stops playback.
pub struct MicSink {
    tx: SyncSender<Vec<u8>>,
}

impl MicSink {
    /// Opens the VB-CABLE endpoint and starts the playback thread.
    pub fn start() -> Result<Self> {
        let (tx, rx) = sync_channel::<Vec<u8>>(32);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        std::thread::Builder::new()
            .name("pd-mic".into())
            .spawn(move || {
                if let Err(e) = imp::play(rx, ready_tx.clone()) {
                    let _ = ready_tx.send(Err(format!("{e:#}")));
                }
            })?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self { tx }),
            Ok(Err(e)) => Err(anyhow::anyhow!(e)),
            Err(e) => Err(anyhow::anyhow!("microphone init timed out: {e}")),
        }
    }

    /// Queues one Opus packet. A full queue drops it: late voice is useless.
    pub fn push(&self, opus: Vec<u8>) {
        if let Err(TrySendError::Full(_)) = self.tx.try_send(opus) {
            tracing::debug!("mic packet dropped, player behind");
        }
    }
}

/// Picks the VB-CABLE playback endpoint out of the render endpoint names.
/// "CABLE Input" is the standard cable; any other "CABLE" name is a fallback
/// for the A/B editions.
pub fn pick_cable(names: &[String]) -> Option<usize> {
    let lower: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
    lower
        .iter()
        .position(|n| n.contains("cable input"))
        .or_else(|| lower.iter().position(|n| n.contains("cable")))
}

/// Pushes decoded samples, dropping the oldest past [`MAX_QUEUE`].
fn enqueue(queue: &mut std::collections::VecDeque<i16>, pcm: &[i16]) {
    queue.extend(pcm.iter().copied());
    if queue.len() > MAX_QUEUE {
        let extra = queue.len() - MAX_QUEUE;
        queue.drain(..extra);
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use anyhow::{anyhow, bail};
    use std::collections::VecDeque;
    use std::sync::mpsc::RecvTimeoutError;
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::{
        eRender, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
        MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE, WAVEFORMATEX,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
        STGM_READ,
    };

    const WAVE_FORMAT_PCM: u16 = 1;
    const BUFFER_100NS: i64 = 1_000_000; // 100 ms

    pub fn play(
        rx: Receiver<Vec<u8>>,
        ready: std::sync::mpsc::Sender<Result<(), String>>,
    ) -> Result<()> {
        let co = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if co.is_err() && co != windows::Win32::Foundation::RPC_E_CHANGED_MODE {
            bail!("CoInitializeEx failed: {co:?}");
        }
        let result = run(rx, ready);
        unsafe { CoUninitialize() };
        result
    }

    fn find_cable(enumerator: &IMMDeviceEnumerator) -> Result<IMMDevice> {
        unsafe {
            let list = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            let count = list.GetCount()?;
            let mut devices = Vec::new();
            let mut names = Vec::new();
            for i in 0..count {
                let device = list.Item(i)?;
                let name = device
                    .OpenPropertyStore(STGM_READ)
                    .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName))
                    .map(|v| v.to_string())
                    .unwrap_or_default();
                names.push(name);
                devices.push(device);
            }
            let index = pick_cable(&names).ok_or_else(|| anyhow!(MISSING))?;
            tracing::info!(endpoint = %names[index], "mic playback endpoint");
            Ok(devices.swap_remove(index))
        }
    }

    fn run(
        rx: Receiver<Vec<u8>>,
        ready: std::sync::mpsc::Sender<Result<(), String>>,
    ) -> Result<()> {
        let mut decoder = opus::Decoder::new(RATE, opus::Channels::Mono)
            .map_err(|e| anyhow!("opus decoder: {e}"))?;
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = match find_cable(&enumerator) {
                Ok(d) => d,
                Err(e) => {
                    let _ = ready.send(Err(format!("{e:#}")));
                    return Ok(());
                }
            };
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            // Windows converts this to the cable's own mix format.
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM,
                nChannels: 1,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * 2,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            if let Err(e) = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                BUFFER_100NS,
                0,
                &format,
                None,
            ) {
                let _ = ready.send(Err(format!("cannot open VB-CABLE: {e}")));
                return Ok(());
            }
            let buffer_frames = client.GetBufferSize()? as usize;
            let render: IAudioRenderClient = client.GetService()?;
            client.Start()?;
            let _ = ready.send(Ok(()));
            tracing::info!(buffer_frames, "mic playback started");

            let mut queue: VecDeque<i16> = VecDeque::with_capacity(MAX_QUEUE * 2);
            let mut pcm = vec![0i16; FRAME * 6];
            loop {
                match rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(packet) => {
                        if let Ok(n) = decoder.decode(&packet, &mut pcm, false) {
                            enqueue(&mut queue, &pcm[..n]);
                        }
                        // Drain whatever else already arrived.
                        while let Ok(packet) = rx.try_recv() {
                            if let Ok(n) = decoder.decode(&packet, &mut pcm, false) {
                                enqueue(&mut queue, &pcm[..n]);
                            }
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                let padding = client.GetCurrentPadding().unwrap_or(0) as usize;
                let free = buffer_frames.saturating_sub(padding);
                let n = free.min(queue.len());
                if n == 0 {
                    continue;
                }
                let data = render.GetBuffer(n as u32)? as *mut i16;
                let out = std::slice::from_raw_parts_mut(data, n);
                for (slot, sample) in out.iter_mut().zip(queue.drain(..n)) {
                    *slot = sample;
                }
                render.ReleaseBuffer(n as u32, 0)?;
            }
            let _ = client.Stop();
            tracing::info!("mic playback stopped");
            Ok(())
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn play(
        _rx: Receiver<Vec<u8>>,
        ready: std::sync::mpsc::Sender<Result<(), String>>,
    ) -> Result<()> {
        let _ = ready.send(Err(
            "microphone playback is only implemented on Windows".into()
        ));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_cable_input_over_other_cables() {
        let names = vec![
            "Speakers (Realtek)".to_string(),
            "CABLE-A Input (VB-Audio Cable A)".to_string(),
            "CABLE Input (VB-Audio Virtual Cable)".to_string(),
        ];
        assert_eq!(pick_cable(&names), Some(2));
    }

    #[test]
    fn falls_back_to_any_cable_and_none_without() {
        assert_eq!(
            pick_cable(&["CABLE-A Input (VB-Audio Cable A)".to_string()]),
            Some(0)
        );
        assert_eq!(pick_cable(&["Speakers".to_string()]), None);
    }

    #[test]
    fn queue_keeps_only_the_newest_audio() {
        let mut q = std::collections::VecDeque::new();
        let chunk: Vec<i16> = (0..FRAME as i16).collect();
        for _ in 0..20 {
            enqueue(&mut q, &chunk);
        }
        assert_eq!(q.len(), MAX_QUEUE);
        assert_eq!(*q.back().unwrap(), FRAME as i16 - 1);
    }
}
