//! Screen capture. Windows: Windows.Graphics.Capture via `windows-capture`;
//! other platforms: synthetic frames so the pipeline can still be exercised.

#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    /// Packed BGRA8, no padding.
    pub bgra: Vec<u8>,
    /// Monotonic timestamp in microseconds since capture start.
    pub ts_us: u64,
}

#[derive(Debug, Clone)]
pub struct Display {
    pub index: u32,
    pub name: String,
    /// Windows device name (`\\.\DISPLAYn`). DXGI capture resolves the output
    /// through this rather than trusting enumeration order, which changes when
    /// a virtual monitor comes and goes.
    pub device_name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    /// Highest refresh the monitor reports. Host fps is clamped to this.
    pub max_fps: u32,
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::SyncSender;
    use std::sync::Arc;
    use std::time::Instant;

    use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
    use windows_capture::frame::Frame;
    use windows_capture::graphics_capture_api::InternalCaptureControl;
    use windows_capture::monitor::Monitor;
    use windows_capture::settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    };

    pub struct VideoHandler {
        tx: SyncSender<CapturedFrame>,
        stop: Arc<AtomicBool>,
        start: Instant,
        log: bool,
        last: Option<Instant>,
    }

    impl GraphicsCaptureApiHandler for VideoHandler {
        type Flags = (SyncSender<CapturedFrame>, Arc<AtomicBool>);
        type Error = Box<dyn std::error::Error + Send + Sync>;

        fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
            Ok(Self {
                tx: ctx.flags.0,
                stop: ctx.flags.1,
                start: Instant::now(),
                log: std::env::var("PD_CAPTURE_LOG").is_ok(),
                last: None,
            })
        }

        fn on_frame_arrived(
            &mut self,
            frame: &mut Frame,
            control: InternalCaptureControl,
        ) -> Result<(), Self::Error> {
            if self.stop.load(Ordering::Relaxed) {
                control.stop();
                return Ok(());
            }
            let arrived = Instant::now();
            let width = frame.width();
            let height = frame.height();
            let mut scratch = Vec::new();
            let bgra = {
                let buf = match frame.buffer() {
                    Ok(buf) => buf,
                    Err(e) => {
                        // A game switching displays or a transient DWM surface
                        // error must not end the whole capture session.
                        tracing::debug!(error = %e, "capture frame unavailable, skipping");
                        return Ok(());
                    }
                };
                // Drops row padding so the encoder sees a packed BGRA image.
                buf.as_nopadding_buffer(&mut scratch).to_vec()
            };
            let copy_ms = arrived.elapsed().as_secs_f64() * 1000.0;
            if self.log {
                let gap = self
                    .last
                    .map(|t| arrived.duration_since(t).as_secs_f64() * 1000.0)
                    .unwrap_or(0.0);
                tracing::info!(gap_ms = gap, copy_ms, "capture frame");
            }
            self.last = Some(arrived);
            let _ = self.tx.try_send(CapturedFrame {
                width,
                height,
                bgra,
                ts_us: self.start.elapsed().as_micros() as u64,
            });
            Ok(())
        }

        fn on_closed(&mut self) -> Result<(), Self::Error> {
            self.stop.store(true, Ordering::Relaxed);
            Ok(())
        }
    }

    /// Starts capture on the primary monitor in a background thread.
    pub fn start_primary(
        fps: u32,
        tx: SyncSender<CapturedFrame>,
        stop: Arc<AtomicBool>,
    ) -> anyhow::Result<()> {
        start_monitor(Monitor::primary()?, fps, tx, stop)
    }

    /// Starts capture on the monitor at `index` (as reported by `displays()`).
    pub fn start_display(
        index: u32,
        fps: u32,
        tx: SyncSender<CapturedFrame>,
        stop: Arc<AtomicBool>,
    ) -> anyhow::Result<()> {
        let monitors = Monitor::enumerate()?;
        let monitor = monitors
            .into_iter()
            .nth(index as usize)
            .ok_or_else(|| anyhow::anyhow!("display {index} does not exist"))?;
        start_monitor(monitor, fps, tx, stop)
    }

    /// Starts capture on the monitor whose Windows device name is `name`.
    /// Enumeration order changes when a virtual display is added, so the host
    /// resolves the display by name instead of by index.
    pub fn start_display_by_name(
        name: &str,
        fps: u32,
        tx: SyncSender<CapturedFrame>,
        stop: Arc<AtomicBool>,
    ) -> anyhow::Result<()> {
        let monitors = Monitor::enumerate()?;
        let monitor = monitors
            .into_iter()
            .find(|m| {
                m.device_name()
                    .map(|n| n.eq_ignore_ascii_case(name))
                    .unwrap_or(false)
            })
            .ok_or_else(|| anyhow::anyhow!("display {name} does not exist"))?;
        start_monitor(monitor, fps, tx, stop)
    }

    fn start_monitor(
        monitor: Monitor,
        fps: u32,
        tx: SyncSender<CapturedFrame>,
        stop: Arc<AtomicBool>,
    ) -> anyhow::Result<()> {
        let interval = if fps == 0 {
            MinimumUpdateIntervalSettings::Default
        } else {
            MinimumUpdateIntervalSettings::Custom(std::time::Duration::from_micros(
                1_000_000 / fps as u64,
            ))
        };
        let settings = Settings::new(
            monitor,
            CursorCaptureSettings::WithCursor,
            DrawBorderSettings::WithoutBorder,
            SecondaryWindowSettings::Default,
            interval,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            (tx, stop),
        );
        std::thread::Builder::new()
            .name("pd-capture".into())
            .spawn(move || {
                if let Err(e) = VideoHandler::start(settings) {
                    tracing::error!(error = %e, "capture stopped");
                }
            })?;
        Ok(())
    }

    pub fn displays() -> Vec<Display> {
        let mut out = Vec::new();
        if let Ok(monitors) = Monitor::enumerate() {
            // Enumeration order is not the primary flag; ask Windows which
            // output actually owns the origin so the app can label it right.
            let primary_name = Monitor::primary().ok().and_then(|m| m.device_name().ok());
            for (i, m) in monitors.iter().enumerate() {
                let w = m.width().unwrap_or(0);
                let h = m.height().unwrap_or(0);
                let device_name = m.device_name().unwrap_or_default();
                out.push(Display {
                    index: i as u32,
                    name: m.name().unwrap_or_else(|_| format!("display {i}")),
                    primary: match primary_name.as_deref() {
                        Some(primary) => primary.eq_ignore_ascii_case(&device_name),
                        None => i == 0,
                    },
                    device_name,
                    width: w,
                    height: h,
                    max_fps: m.refresh_rate().unwrap_or(60).clamp(1, 240),
                });
            }
        }
        out
    }
}

#[cfg(windows)]
pub use win::{displays as list_displays, start_display, start_display_by_name, start_primary};

/// Synthetic source for non-Windows hosts and tests.
#[cfg_attr(windows, allow(dead_code))]
pub fn synthetic_frame(width: u32, height: u32, tick: u64) -> CapturedFrame {
    let mut bgra = vec![0u8; (width * height * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let i = ((y * width + x) * 4) as usize;
            bgra[i] = (x as u8).wrapping_add(tick as u8);
            bgra[i + 1] = (y as u8).wrapping_add((tick >> 1) as u8);
            bgra[i + 2] = 128;
            bgra[i + 3] = 255;
        }
    }
    CapturedFrame {
        width,
        height,
        bgra,
        ts_us: tick * 16_666,
    }
}

#[cfg(not(windows))]
pub fn list_displays() -> Vec<Display> {
    vec![Display {
        index: 0,
        name: "synthetic".into(),
        device_name: String::new(),
        width: 640,
        height: 360,
        primary: true,
        max_fps: 60,
    }]
}
