//! Window capture for a host that runs as LocalSystem.
//!
//! Windows.Graphics.Capture depends on a per-user service, so it refuses
//! LocalSystem, impersonating or not. A copy of this program running as the
//! signed-in user captures instead and shares its GPU textures with the host.
//!
//! The helper writes lines to its stdout: `open <w> <h> <handle>...` once, then
//! `frame <slot>` per picture, or `error <text>`. The host writes `cursor 0|1`
//! to its stdin, whose end also ends the helper.

use anyhow::{anyhow, bail, Context, Result};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{
    channel, sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11Device1, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX,
    D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIKeyedMutex, IDXGIResource1, DXGI_SHARED_RESOURCE_READ,
    DXGI_SHARED_RESOURCE_WRITE,
};
use windows::Win32::System::Threading::GetCurrentProcess;

use crate::capture_dxgi::TextureFrame;
use crate::capture_window::{cursor_wanted, POOL};

pub const FLAG: &str = "--window-capture";

/// Textures shared between the two processes.
const SLOTS: usize = 3;

fn textures(
    device: &ID3D11Device,
    w: u32,
    h: u32,
    n: usize,
    misc: u32,
) -> Result<Vec<ID3D11Texture2D>> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: misc,
    };
    (0..n)
        .map(|_| {
            let mut texture = None;
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }?;
            texture.ok_or_else(|| anyhow!("no texture"))
        })
        .collect()
}

/// Identifies the GPU, so that both processes use the same one.
fn adapter_id(device: &ID3D11Device) -> Result<i64> {
    let luid = unsafe { device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()? }.AdapterLuid;
    Ok((luid.HighPart as i64) << 32 | luid.LowPart as i64)
}

/// Copies between textures while holding the lock of the shared one.
fn copy_locked(
    device: &ID3D11Device,
    shared: &ID3D11Texture2D,
    to: &ID3D11Texture2D,
    from: &ID3D11Texture2D,
) -> Result<()> {
    let lock: IDXGIKeyedMutex = shared.cast()?;
    // Called raw: a timeout is a "success" code, which the wrapper hides.
    let got = unsafe { (Interface::vtable(&lock).AcquireSync)(lock.as_raw(), 0, 500) };
    if got.0 != 0 {
        bail!("shared picture is locked: {:#x}", got.0);
    }
    unsafe {
        device.GetImmediateContext()?.CopyResource(to, from);
        lock.ReleaseSync(0)?;
    }
    Ok(())
}

/// The helper process: `--window-capture <id> <fps> <adapter> <cursor>`.
pub fn run(args: &[String]) {
    if let Err(e) = capture(args) {
        let _ = say(&format!("error {e:#}").replace(['\r', '\n'], " "));
    }
}

fn say(line: &str) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}")?;
    out.flush()
}

fn set_cursor(on: bool) {
    crate::cursor_blend::HIDDEN.store(!on, Ordering::Relaxed);
}

fn capture(args: &[String]) -> Result<()> {
    let at = args.iter().position(|a| a == FLAG).context("no flag")?;
    let [id, fps, adapter, cursor] = args.get(at + 1..at + 5).context("arguments missing")? else {
        bail!("arguments missing");
    };
    let (id, fps, adapter): (u32, u32, i64) = (id.parse()?, fps.parse()?, adapter.parse()?);
    set_cursor(cursor == "1");
    std::thread::spawn(|| {
        for line in std::io::stdin().lines().map_while(|l| l.ok()) {
            match line.as_str() {
                "cursor 1" => set_cursor(true),
                "cursor 0" => set_cursor(false),
                _ => {}
            }
        }
        // The host is done, or gone.
        std::process::exit(0);
    });

    let device = crate::capture_dxgi::adapter_devices()
        .into_iter()
        .find(|d| adapter_id(d).is_ok_and(|a| a == adapter))
        .context("the host's GPU is not available")?;
    let (tx, rx) = sync_channel(1);
    let stop = Arc::new(AtomicBool::new(false));
    let lost = Arc::new(AtomicBool::new(false));
    let (w, h) = crate::capture_window::start_here(device.clone(), id, fps, tx, stop, lost)?;
    let misc = D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0 | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0;
    let slots = textures(&device, w, h, SLOTS, misc as u32)?;
    let mut hello = format!("open {w} {h}");
    for slot in &slots {
        let resource: IDXGIResource1 = slot.cast()?;
        let access = DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0;
        // Unnamed, so only a process that may open this one can reach it.
        let handle = unsafe { resource.CreateSharedHandle(None, access, PCWSTR::null()) }?;
        hello += &format!(" {}", handle.0 as usize);
    }
    say(&hello)?;
    let mut next = 0;
    while let Ok(frame) = rx.recv() {
        copy_locked(&device, &slots[next], &slots[next], &frame.texture)?;
        say(&format!("frame {next}"))?;
        next = (next + 1) % SLOTS;
    }
    Ok(())
}

/// The host's end of a running helper.
struct Helper {
    child: crate::desktop::PipedChild,
    lines: Receiver<String>,
    device: ID3D11Device,
    slots: Vec<ID3D11Texture2D>,
    pool: Vec<ID3D11Texture2D>,
    next: usize,
    size: (u32, u32),
}

impl Helper {
    fn open(
        device: ID3D11Device,
        id: u32,
        fps: u32,
        cursor: bool,
        stop: &AtomicBool,
    ) -> Result<Self> {
        let exe = std::env::current_exe()?.display().to_string();
        let args = [
            FLAG.to_string(),
            id.to_string(),
            fps.to_string(),
            adapter_id(&device)?.to_string(),
            u8::from(cursor).to_string(),
        ];
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut child =
            crate::desktop::pipe_as_console_user(&exe, &args).map_err(|e| anyhow!(e))?;
        let out: File = child.stdout.take().context("no output pipe")?;
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(|l| l.ok()) {
                if tx.send(line).is_err() {
                    return;
                }
            }
        });

        let started = Instant::now();
        let hello = loop {
            match lines.recv_timeout(Duration::from_millis(50)) {
                Ok(line) => break line,
                Err(RecvTimeoutError::Disconnected) => bail!("the window helper ended"),
                Err(_) if stop.load(Ordering::Relaxed) => bail!("capture cancelled"),
                Err(_) if started.elapsed() > Duration::from_secs(5) => {
                    bail!("the window helper did not start")
                }
                Err(_) => {}
            }
        };
        let (w, h, handles) = parse_open(&hello)?;
        let opener: ID3D11Device1 = device.cast()?;
        let mut slots = Vec::with_capacity(SLOTS);
        for theirs in handles {
            let mut ours = HANDLE::default();
            unsafe {
                DuplicateHandle(
                    child.process,
                    HANDLE(theirs as *mut _),
                    GetCurrentProcess(),
                    &mut ours,
                    0,
                    false,
                    DUPLICATE_SAME_ACCESS,
                )
            }?;
            let texture = unsafe { opener.OpenSharedResource1::<ID3D11Texture2D>(ours) };
            unsafe {
                let _ = CloseHandle(ours);
            }
            let texture = texture?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { texture.GetDesc(&mut desc) };
            if (desc.Width, desc.Height, desc.Format) != (w, h, DXGI_FORMAT_B8G8R8A8_UNORM) {
                bail!("the window helper shared an unexpected texture");
            }
            slots.push(texture);
        }
        let pool = textures(&device, w, h, POOL, 0)?;
        Ok(Self {
            child,
            lines,
            device,
            slots,
            pool,
            next: 0,
            size: (w, h),
        })
    }

    /// Newest picture, or `None` when nothing came within a few milliseconds.
    fn acquire(&mut self) -> Result<Option<ID3D11Texture2D>> {
        let mut line = match self.lines.recv_timeout(Duration::from_millis(10)) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => return Ok(None),
            Err(RecvTimeoutError::Disconnected) => bail!("the window helper ended"),
        };
        while let Ok(newer) = self.lines.try_recv() {
            line = newer;
        }
        let slot = line
            .strip_prefix("frame ")
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|n| self.slots.get(n))
            .ok_or_else(|| anyhow!("window helper: {line}"))?;
        let texture = self.pool[self.next].clone();
        self.next = (self.next + 1) % self.pool.len();
        copy_locked(&self.device, slot, &texture, slot)?;
        Ok(Some(texture))
    }
}

fn parse_open(line: &str) -> Result<(u32, u32, Vec<usize>)> {
    let rest = line
        .strip_prefix("open ")
        .ok_or_else(|| anyhow!("{}", line.strip_prefix("error ").unwrap_or(line)))?;
    let numbers: Vec<usize> = rest
        .split(' ')
        .map(|n| n.parse::<usize>())
        .collect::<Result<_, _>>()?;
    match numbers.as_slice() {
        [w, h, handles @ ..] if handles.len() == SLOTS => {
            Ok((u32::try_from(*w)?, u32::try_from(*h)?, handles.to_vec()))
        }
        _ => bail!("unexpected greeting from the window helper"),
    }
}

/// Same contract as `capture_window::start`, through a helper process.
pub fn start(
    device: ID3D11Device,
    id: u32,
    fps: u32,
    tx: SyncSender<TextureFrame>,
    stop: Arc<AtomicBool>,
    lost: Arc<AtomicBool>,
) -> Result<(u32, u32)> {
    let (size_tx, size_rx) = sync_channel(1);
    std::thread::Builder::new()
        .name("pd-window-helper".into())
        .spawn(move || {
            let mut cursor = cursor_wanted();
            let mut helper = match Helper::open(device, id, fps, cursor, &stop) {
                Ok(helper) => helper,
                Err(e) => {
                    let _ = size_tx.send(Err(e));
                    return;
                }
            };
            let _ = size_tx.send(Ok(helper.size));
            let started = Instant::now();
            let mut waiting: Option<TextureFrame> = None;
            while !stop.load(Ordering::Relaxed) {
                if cursor != cursor_wanted() {
                    cursor = !cursor;
                    let line = format!("cursor {}\n", u8::from(cursor));
                    let _ = helper.child.stdin.write_all(line.as_bytes());
                }
                if waiting.is_none() {
                    match helper.acquire() {
                        Ok(texture) => {
                            waiting = texture.map(|texture| TextureFrame {
                                texture,
                                ts_us: started.elapsed().as_micros() as u64,
                            })
                        }
                        Err(e) => {
                            tracing::info!(error = %e, "window capture stopped");
                            lost.store(true, Ordering::Relaxed);
                            return;
                        }
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(2));
                }
                // Never drop the newest picture: a still window sends no other.
                if let Some(frame) = waiting.take() {
                    match tx.try_send(frame) {
                        Ok(()) => {}
                        Err(TrySendError::Full(frame)) => waiting = Some(frame),
                        Err(TrySendError::Disconnected(_)) => return,
                    }
                }
            }
        })?;
    size_rx
        .recv_timeout(Duration::from_secs(8))
        .map_err(|_| anyhow!("window capture did not start"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greeting_is_checked() {
        assert_eq!(
            parse_open("open 640 480 4 8 12").unwrap(),
            (640, 480, vec![4, 8, 12])
        );
        assert!(parse_open("open 640 480 4 8").is_err());
        assert!(parse_open("open 640 x 4 8 12").is_err());
        let refused = parse_open("error the window is closed").unwrap_err();
        assert_eq!(refused.to_string(), "the window is closed");
    }
}
