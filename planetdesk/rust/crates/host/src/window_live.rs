//! Opt-in live check of the single-window view: the real client library talks to
//! the real session code over loopback QUIC, against two windows it opens.
//!
//! It moves the mouse and takes the focus for about 30 s:
//! `cargo test -p planetdesk-host window_live -- --ignored --nocapture`

use planetdesk_client::{Client, Frame};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, SetWindowPos, ShowWindowAsync, SWP_NOACTIVATE, SWP_NOZORDER, SW_MINIMIZE,
    SW_RESTORE, WM_CLOSE,
};

const PORT: u16 = 47999;

/// A green window that logs clicks and keys, and a red one that covers it.
const WINDOWS: &str = r#"
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type 'public class Dpi { [System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool SetProcessDPIAware(); }'
[void][Dpi]::SetProcessDPIAware()
$log = $args[0]
$f = New-Object Windows.Forms.Form
$f.Text = 'pd-live-target'; $f.StartPosition = 'Manual'; $f.Location = '200,150'; $f.Size = '900,640'
$f.BackColor = [Drawing.Color]::FromArgb(0, 160, 0); $f.KeyPreview = $true
$p = New-Object Windows.Forms.Panel
$p.SetBounds(20, 20, 60, 60); $f.Controls.Add($p)
$f.Add_MouseDown({ $s = [Windows.Forms.Cursor]::Position; Add-Content $log "click $($s.X) $($s.Y)" })
$f.Add_KeyDown({ Add-Content $log "key $($_.KeyCode)" })
$t = New-Object Windows.Forms.Timer; $t.Interval = 15; $script:n = 0
$t.Add_Tick({ $script:n++; $p.BackColor = [Drawing.Color]::FromArgb(0, 0, ($script:n * 8) % 256) })
$t.Start()
$c = New-Object Windows.Forms.Form
$c.Text = 'pd-live-cover'; $c.StartPosition = 'Manual'; $c.Location = '150,100'; $c.Size = '1000,740'
$c.BackColor = [Drawing.Color]::Red
$f.Add_Shown({ $c.Show(); $c.Activate() })
[Windows.Forms.Application]::Run($f)
"#;

struct Windows(std::process::Child, std::path::PathBuf);

impl Drop for Windows {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

fn wait<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(v) = check() {
            println!("{what}: {} ms", started.elapsed().as_millis());
            return v;
        }
        assert!(
            started.elapsed() < Duration::from_secs(12),
            "timed out: {what}"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn hwnd(id: u32) -> HWND {
    HWND(id as i32 as isize as *mut _)
}

/// Share of clearly green and clearly red pixels, in percent.
fn colours(f: &Frame) -> (usize, usize) {
    let (mut green, mut red) = (0, 0);
    for p in f.rgba.chunks_exact(4) {
        if p[1] > 110 && p[0] < 70 && p[2] < 70 {
            green += 1;
        }
        if p[0] > 180 && p[1] < 70 && p[2] < 70 {
            red += 1;
        }
    }
    let total = (f.width * f.height).max(1) as usize;
    (green * 100 / total, red * 100 / total)
}

#[test]
#[ignore = "opens windows and moves the mouse on the real desktop"]
fn window_live() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("info,webrtc=warn")
        .try_init();
    let dir = std::env::temp_dir().join(format!("pd-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (script, log) = (dir.join("windows.ps1"), dir.join("events.txt"));
    std::fs::write(&script, WINDOWS).unwrap();
    let child = std::process::Command::new("powershell")
        .args(["-NoProfile", "-STA", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg(&log)
        .spawn()
        .unwrap();
    let _windows = Windows(child, dir);
    let events = || std::fs::read_to_string(&log).unwrap_or_default();

    let identity = planetdesk_core::quic::Identity::generate().unwrap();
    let pin = identity.cert_hash.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], PORT));
            let endpoint = planetdesk_core::quic::server_endpoint(addr, &identity).unwrap();
            while let Some(incoming) = endpoint.accept().await {
                let io = crate::server::SessionIo::quic(incoming.await.unwrap())
                    .await
                    .unwrap();
                crate::server::spawn_session(io, planetdesk_core::SessionConfig::default());
            }
        });
    });
    let device = crate::assist::init();
    let code = crate::assist::start();
    planetdesk_client::set_lan_pin(&pin);
    planetdesk_client::set_assist(&device, &code);

    let client = Client::start(format!("127.0.0.1:{PORT}"));
    let shared = client.shared();
    let look = || shared.lock().unwrap_or_else(|e| e.into_inner());
    let frame = || -> Option<Arc<Frame>> { look().frame.clone() };
    wait("whole screen streaming", || frame());
    assert!(look().stats.window_supported);

    let list = || {
        let before = look().stats.window_lists;
        assert!(client.list_windows());
        wait("window list", || {
            let s = look();
            (s.stats.window_lists > before).then(|| s.stats.windows.clone())
        })
    };
    let id = wait("target listed", || {
        let rows = list();
        rows.iter().any(|w| w.title == "pd-live-cover").then_some(())?;
        rows.iter()
            .find(|w| w.title == "pd-live-target")
            .map(|w| w.id)
    });

    // The size of the picture has to follow the window's.
    let shows_window = || {
        let (_, _, w, h) = crate::capture_window::bounds(id)?;
        let f = frame()?;
        let s = look();
        (s.stats.window_id == id
            && f.width.abs_diff(w as u32) <= 2
            && f.height.abs_diff(h as u32) <= 2)
            .then_some(f)
    };

    std::thread::sleep(Duration::from_millis(500));
    assert!(client.select_window(id));
    wait("window streaming", shows_window);
    std::thread::sleep(Duration::from_millis(500));

    // Put the cover back in front: it must not show up in the picture.
    let cover = list()
        .iter()
        .find(|w| w.title == "pd-live-cover")
        .unwrap()
        .id;
    let holder = || unsafe {
        let front = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
        let mut text = [0u16; 128];
        let n = windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(front, &mut text);
        format!("{front:?} {:?}", String::from_utf16_lossy(&text[..n as usize]))
    };
    println!("focus target={id:#x} cover={cover:#x}, before: {}", holder());
    let started = Instant::now();
    crate::capture_window::bring_to_front(cover);
    println!("focus call took {} us", started.elapsed().as_micros());
    let mut last = String::new();
    while started.elapsed() < Duration::from_millis(600) {
        let now = holder();
        if now != last {
            println!("focus at {} us: {now}", started.elapsed().as_micros());
            last = now;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(crate::capture_window::in_front(cover), "cover not in front");
    std::thread::sleep(Duration::from_millis(700));
    let (green, red) = colours(&frame().unwrap());
    println!("covered: green={green}% red={red}%");
    assert!(green > 70 && red == 0);

    let (from, at) = (look().stats.frames, Instant::now());
    std::thread::sleep(Duration::from_secs(3));
    let fps = (look().stats.frames - from) as f32 / at.elapsed().as_secs_f32();
    println!("changing window: {fps:.1} fps");
    assert!(fps > 20.0);

    // A click and a key go to the picked window, not to the one covering it.
    let click = |what: &str| {
        let seen = events().matches("click").count();
        client.pointer(0.5, 0.5, 0);
        client.pointer(0.5, 0.5, 1);
        std::thread::sleep(Duration::from_millis(60));
        client.pointer(0.5, 0.5, 0);
        let line = wait(what, || {
            let text = events();
            let clicks: Vec<&str> = text.lines().filter(|l| l.starts_with("click")).collect();
            (clicks.len() > seen).then(|| clicks[clicks.len() - 1].to_string())
        });
        let n: Vec<i32> = line
            .split(' ')
            .skip(1)
            .map(|v| v.parse().unwrap())
            .collect();
        let (x, y, w, h) = crate::capture_window::bounds(id).unwrap();
        println!("{line}, window centre {} {}", x + w / 2, y + h / 2);
        assert!((n[0] - x - w / 2).abs() <= 3 && (n[1] - y - h / 2).abs() <= 3);
    };
    click("click while covered");
    client.key(0x1E, true);
    client.key(0x1E, false);
    wait("key", || events().contains("key ").then_some(()));

    unsafe {
        SetWindowPos(
            hwnd(id),
            None,
            420,
            260,
            1100,
            700,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .unwrap();
    }
    std::thread::sleep(Duration::from_millis(100));
    wait("picture after a move and resize", shows_window);
    std::thread::sleep(Duration::from_millis(300));
    click("click after the move");

    unsafe {
        let _ = ShowWindowAsync(hwnd(id), SW_MINIMIZE);
    }
    wait("minimized reported", || {
        (look().stats.window_status == "minimized").then_some(())
    });
    assert_eq!(look().stats.req_window_id, id);
    unsafe {
        let _ = ShowWindowAsync(hwnd(id), SW_RESTORE);
    }
    wait("status cleared after restore", || {
        look().stats.window_status.is_empty().then_some(())
    });
    std::thread::sleep(Duration::from_millis(500));
    let from = look().stats.frames;
    wait("streaming after restore", || {
        (look().stats.frames > from + 10).then_some(())
    });
    assert!(colours(&frame().unwrap()).0 > 70);

    assert!(client.select_window(0));
    let whole = |what: &str| {
        wait(what, || {
            let s = look();
            let f = s.frame.clone()?;
            (s.stats.window_id == 0 && f.width > 1200 && colours(&f).0 < 70).then_some(())
        })
    };
    whole("back to the whole screen");
    assert!(client.select_window(id));
    wait("window again", shows_window);

    unsafe { PostMessageW(Some(hwnd(id)), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
    wait("closed reported", || {
        (look().stats.window_status == "closed").then_some(())
    });
    whole("whole screen after close");
    assert_eq!(look().stats.req_window_id, 0);
}
