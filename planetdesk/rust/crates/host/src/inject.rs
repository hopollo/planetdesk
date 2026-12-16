//! Input injection.
//!
//! P1: SendInput-style absolute pointer + key injection is implemented in the
//! `windows` backend; touch is mapped to a left-button drag at the normalized
//! position. Gamepads use ViGEmBus later.

use planetdesk_protocol::{InputGamepad, InputKey, InputPointer, InputTouch};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Mutex;

pub fn pointer(ev: &InputPointer) {
    let action = if ev.relative {
        Action::PointerRelative {
            dx: ev.move_dx,
            dy: ev.move_dy,
            buttons: ev.buttons,
        }
    } else {
        Action::Pointer {
            x: ev.x,
            y: ev.y,
            buttons: ev.buttons,
            absolute: ev.absolute,
        }
    };
    let _ = send(action);
}

/// Relative game-mouse motion, in mouse units. `dx`/`dy` are deltas, so the
/// host sends a bare MOVE and a pointer-locked FPS camera turns instead of the
/// cursor snapping to a normalized position.
pub fn pointer_relative(dx: i32, dy: i32, buttons: u32) {
    let _ = send(Action::PointerRelative { dx, dy, buttons });
}

pub fn touch(ev: &InputTouch) {
    // Single-finger events map to a pointer with the left button held.
    if let Some(p) = ev.points.first() {
        let down = ev.action == 0 || ev.action == 1;
        let _ = send(Action::Pointer {
            x: p.x,
            y: p.y,
            buttons: if down { 1 } else { 0 },
            absolute: true,
        });
    }
    if ev.wheel != 0 {
        let _ = send(Action::Scroll {
            dx: 0,
            dy: ev.wheel * 120,
        });
    }
}

pub fn key(ev: &InputKey) {
    let _ = send(Action::Key {
        scancode: ev.scancode,
        down: ev.down,
    });
}

/// A key event whose scancode carries this bit is a Unicode code point in the
/// low 21 bits instead: typed text from a phone keyboard.
pub const UNICODE_FLAG: u32 = 0x4000_0000;

pub fn gamepad(ev: &InputGamepad) {
    crate::gamepad::update(ev);
}

/// Unplugs every virtual pad. Called when the session loop ends so a dropped
/// controller does not linger in Windows' device list.
pub fn gamepad_reset() {
    crate::gamepad::reset();
}

pub fn scroll(dx: i32, dy: i32) {
    let _ = send(Action::Scroll { dx, dy });
}

/// Sends a Windows shortcut chord through the input worker.
pub fn chord(modifiers: &[u8], key: u8) {
    let _ = send(Action::Chord {
        modifiers: modifiers.to_vec(),
        key,
    });
}

/// Taps one virtual key through the input worker.
pub fn tap_key(vk: u8) {
    let _ = send(Action::TapKey(vk));
}

/// Wakes a sleeping display with a one-pixel pointer move.
pub fn jiggle_pointer() {
    let _ = send(Action::JigglePointer);
}

/// Blocks or unblocks local keyboard and mouse input. The call runs on the
/// same long-lived worker thread that injects remote input: Windows only lets
/// the thread that called `BlockInput` keep sending input while it is blocked.
/// The system unblocks input on its own if this thread exits or the process
/// crashes.
pub fn set_block_input(enabled: bool) -> Result<bool, String> {
    let (reply_tx, reply_rx) = mpsc::channel();
    if !send(Action::BlockInput {
        enabled,
        reply: reply_tx,
    }) {
        return Err("input worker unavailable".to_string());
    }
    reply_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .map_err(|_| "input worker did not answer".to_string())?
}

enum Action {
    Pointer {
        x: f32,
        y: f32,
        buttons: u32,
        absolute: bool,
    },
    PointerRelative {
        dx: i32,
        dy: i32,
        buttons: u32,
    },
    Key {
        scancode: u32,
        down: bool,
    },
    Scroll {
        dx: i32,
        dy: i32,
    },
    Chord {
        modifiers: Vec<u8>,
        key: u8,
    },
    TapKey(u8),
    JigglePointer,
    BlockInput {
        enabled: bool,
        reply: Sender<Result<bool, String>>,
    },
}

static WORKER: Mutex<Option<Sender<Action>>> = Mutex::new(None);

fn send(action: Action) -> bool {
    let mut slot = WORKER.lock().unwrap();
    let mut action = action;
    for _ in 0..2 {
        if let Some(sender) = slot.as_ref() {
            match sender.send(action) {
                Ok(()) => return true,
                Err(mpsc::SendError(returned)) => action = returned,
            }
        }
        let (sender, receiver) = mpsc::channel();
        match std::thread::Builder::new()
            .name("pd-input".into())
            .spawn(move || worker(receiver))
        {
            Ok(_) => *slot = Some(sender),
            Err(e) => {
                tracing::warn!(error = %e, "cannot start the input worker");
                return false;
            }
        }
    }
    false
}

fn worker(receiver: Receiver<Action>) {
    let mut blocked = false;
    while let Ok(action) = receiver.recv() {
        match action {
            Action::Pointer {
                x,
                y,
                buttons,
                absolute,
            } => {
                inject_pointer(x, y, buttons, absolute);
            }
            Action::PointerRelative { dx, dy, buttons } => {
                crate::desktop::attach_input_desktop();
                imp::pointer_relative(dx, dy, buttons);
            }
            Action::Key { scancode, down } => {
                crate::desktop::attach_input_desktop();
                imp::key(scancode, down);
            }
            Action::Scroll { dx, dy } => {
                crate::desktop::attach_input_desktop();
                imp::scroll(dx, dy);
            }
            Action::Chord { modifiers, key } => {
                crate::desktop::attach_input_desktop();
                imp::chord(&modifiers, key);
            }
            Action::TapKey(vk) => {
                crate::desktop::attach_input_desktop();
                imp::tap_key(vk);
            }
            Action::JigglePointer => {
                crate::desktop::attach_input_desktop();
                imp::jiggle_pointer();
            }
            Action::BlockInput { enabled, reply } => {
                crate::desktop::attach_input_desktop();
                let result = apply_block_input(&mut blocked, enabled);
                let _ = reply.send(result);
            }
        }
    }
    if blocked {
        // The blocking thread is exiting; the system would unblock input on
        // its own, but release explicitly first.
        let _ = imp::block_input(false);
    }
}

fn inject_pointer(x: f32, y: f32, buttons: u32, absolute: bool) {
    crate::desktop::attach_input_desktop();
    imp::pointer(x, y, buttons, absolute);
}

fn apply_block_input(blocked: &mut bool, enabled: bool) -> Result<bool, String> {
    if *blocked == enabled {
        return Ok(*blocked);
    }
    if enabled {
        imp::block_input(true)?;
        *blocked = true;
        tracing::info!("local keyboard and mouse input blocked");
        Ok(true)
    } else {
        if let Err(e) = imp::block_input(false) {
            tracing::warn!(error = %e, "cannot unblock local input");
        } else {
            tracing::info!("local keyboard and mouse input released");
        }
        *blocked = false;
        Ok(false)
    }
}

/// Where the host pointer is, as a fraction of the primary display. The phone
/// draws its on-screen mouse there so it always sits on the real cursor.
pub fn cursor_normalized() -> (f32, f32) {
    imp::cursor_normalized()
}

/// Caps, Num and Scroll lock toggles as Windows sees them. Controllers show
/// these in their overlay and can clear a stuck lock with a key press.
pub fn lock_state() -> (bool, bool, bool) {
    imp::lock_state()
}

/// The streamed monitor sits at this desktop rectangle; pointer coordinates
/// from the phone are relative to it.
pub fn set_target_rect(x: i32, y: i32, w: i32, h: i32) {
    imp::set_target_rect(x, y, w, h)
}

/// Desktop rectangle `(x, y, w, h)` of the streamed monitor, as pointer
/// injection uses it. Overlays (annotate) align to this too.
#[cfg(windows)]
pub fn target_rect() -> (i32, i32, i32, i32) {
    imp::target()
}

/// Same, for monitor `index` in EnumDisplayMonitors order.
pub fn set_display_index(index: u32) {
    imp::set_display_index(index)
}

#[cfg(windows)]
mod imp {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Mutex;

    /// Desktop rectangle (x, y, w, h) of the monitor being streamed. Normalized
    /// pointer coordinates are relative to it, so a second monitor works too.
    static TARGET: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);

    pub(super) fn target() -> (i32, i32, i32, i32) {
        if let Some(r) = *TARGET.lock().unwrap() {
            return r;
        }
        // SAFETY: GetSystemMetrics is safe to call from any thread.
        unsafe { (0, 0, GetSystemMetrics(0), GetSystemMetrics(1)) }
    }

    pub fn set_target_rect(x: i32, y: i32, w: i32, h: i32) {
        if w > 0 && h > 0 {
            *TARGET.lock().unwrap() = Some((x, y, w, h));
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct RECT {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct MONITORINFO {
        cb_size: u32,
        rc_monitor: RECT,
        rc_work: RECT,
        flags: u32,
    }

    unsafe extern "system" fn collect_monitor(
        monitor: isize,
        _hdc: isize,
        _clip: *mut RECT,
        data: isize,
    ) -> i32 {
        let out = &mut *(data as *mut Vec<RECT>);
        let mut info = MONITORINFO {
            cb_size: std::mem::size_of::<MONITORINFO>() as u32,
            rc_monitor: RECT::default(),
            rc_work: RECT::default(),
            flags: 0,
        };
        if GetMonitorInfoW(monitor, &mut info) != 0 {
            out.push(info.rc_monitor);
        }
        1
    }

    /// Targets monitor `index` in EnumDisplayMonitors order, the order the
    /// windows-capture fallback uses.
    pub fn set_display_index(index: u32) {
        let mut rects: Vec<RECT> = Vec::new();
        // SAFETY: the callback only writes into `rects`, which outlives the call.
        unsafe {
            EnumDisplayMonitors(
                0,
                std::ptr::null(),
                collect_monitor,
                &mut rects as *mut _ as isize,
            );
        }
        if let Some(r) = rects.get(index as usize) {
            set_target_rect(r.left, r.top, r.right - r.left, r.bottom - r.top);
        }
    }

    #[allow(non_snake_case)]
    extern "system" {
        fn GetSystemMetrics(index: i32) -> i32;
        fn mouse_event(flags: u32, dx: i32, dy: i32, data: u32, extra: usize);
        fn GetCursorPos(point: *mut POINT) -> i32;
        fn GetKeyState(vk: i32) -> i16;
        fn GetMonitorInfoW(monitor: isize, info: *mut MONITORINFO) -> i32;
        fn EnumDisplayMonitors(
            hdc: isize,
            clip: *const RECT,
            callback: unsafe extern "system" fn(isize, isize, *mut RECT, isize) -> i32,
            data: isize,
        ) -> i32;
        fn keybd_event(vk: u8, scan: u8, flags: u32, extra: usize);
        fn BlockInput(block: i32) -> i32;
    }

    const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
    const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
    #[repr(C)]
    struct POINT {
        x: i32,
        y: i32,
    }

    const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
    const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
    const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
    const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
    const MOUSEEVENTF_WHEEL: u32 = 0x0800;
    const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
    const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
    const SM_XVIRTUALSCREEN: i32 = 76;
    const SM_YVIRTUALSCREEN: i32 = 77;
    const SM_CXVIRTUALSCREEN: i32 = 78;
    const SM_CYVIRTUALSCREEN: i32 = 79;
    const MOUSEEVENTF_MOVE: u32 = 0x0001;
    const KEYEVENTF_KEYUP: u32 = 0x0002;

    static LAST_BUTTONS: AtomicU32 = AtomicU32::new(0);

    /// Blocks or unblocks local keyboard and mouse input on the calling thread.
    pub fn block_input(enabled: bool) -> Result<(), String> {
        // SAFETY: BlockInput takes a single Boolean flag.
        let ok = unsafe { BlockInput(if enabled { 1 } else { 0 }) } != 0;
        if ok {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error().to_string())
        }
    }

    pub fn chord(modifiers: &[u8], key: u8) {
        // SAFETY: plain key events, same as the system action path used before.
        unsafe {
            for m in modifiers {
                keybd_event(*m, 0, 0, 0);
            }
            keybd_event(key, 0, 0, 0);
            keybd_event(key, 0, KEYEVENTF_KEYUP, 0);
            for m in modifiers.iter().rev() {
                keybd_event(*m, 0, KEYEVENTF_KEYUP, 0);
            }
        }
    }

    pub fn tap_key(vk: u8) {
        // SAFETY: plain key down/up pair.
        unsafe {
            keybd_event(vk, 0, 0, 0);
            keybd_event(vk, 0, KEYEVENTF_KEYUP, 0);
        }
    }

    pub fn jiggle_pointer() {
        // SAFETY: relative one-pixel moves and back.
        unsafe {
            mouse_event(MOUSEEVENTF_MOVE, 1, 0, 0, 0);
            mouse_event(MOUSEEVENTF_MOVE, -1, 0, 0, 0);
        }
    }

    fn apply_buttons(buttons: u32) {
        let last = LAST_BUTTONS.load(Ordering::Relaxed);
        let changed = last ^ buttons;
        let pairs = [
            (1, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            (2, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
            (4, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        ];
        for (bit, down, up) in pairs {
            if changed & bit != 0 {
                let flag = if buttons & bit != 0 { down } else { up };
                // SAFETY: mouse_event is safe to call from any thread.
                unsafe { mouse_event(flag, 0, 0, 0, 0) };
            }
        }
        LAST_BUTTONS.store(buttons, Ordering::Relaxed);
    }

    pub fn pointer(x: f32, y: f32, buttons: u32, _absolute: bool) {
        // Pixel on the streamed monitor, then 0..65535 over the whole virtual
        // desktop, so the pointer lands on that monitor and not the primary.
        let (tx, ty, tw, th) = target();
        let px = tx as f32 + x.clamp(0.0, 1.0) * (tw - 1).max(0) as f32;
        let py = ty as f32 + y.clamp(0.0, 1.0) * (th - 1).max(0) as f32;
        // SAFETY: GetSystemMetrics is safe to call from any thread.
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2),
            )
        };
        let ax = (((px - vx as f32) * 65535.0) / (vw - 1) as f32).round() as i32;
        let ay = (((py - vy as f32) * 65535.0) / (vh - 1) as f32).round() as i32;
        // SAFETY: mouse_event is safe to call from any thread.
        unsafe {
            mouse_event(
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                ax,
                ay,
                0,
                0,
            );
        }
        apply_buttons(buttons);
    }

    pub fn pointer_relative(dx: i32, dy: i32, buttons: u32) {
        // No MOUSEEVENTF_ABSOLUTE: Windows treats dx/dy as a relative delta.
        if dx != 0 || dy != 0 {
            // SAFETY: mouse_event is safe to call from any thread.
            unsafe { mouse_event(MOUSEEVENTF_MOVE, dx, dy, 0, 0) };
        }
        apply_buttons(buttons);
    }

    pub fn key(scancode: u32, down: bool) {
        if scancode & super::UNICODE_FLAG != 0 {
            unicode(scancode & 0x1F_FFFF, down);
            return;
        }
        // Without KEYEVENTF_SCANCODE a zero VK is dropped by games that read
        // virtual keys or raw input. The app sends these as extended keys
        // (arrows, nav block, Win, Menu), matching scancodes.dart.
        const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
        const KEYEVENTF_SCANCODE: u32 = 0x0008;
        let code = (scancode & 0xFF) as u8;
        // Bit 16 marks a real numpad key: never extended, so 0x47-0x53 stay
        // digits instead of turning into Home/arrows/Insert/Delete.
        let numpad = scancode & planetdesk_core::input::SCAN_NUMPAD != 0;
        let extended = !numpad
            && (scancode & 0xFF00 == 0xE000
                || matches!(code, 0x47..=0x49 | 0x4B | 0x4D | 0x4F..=0x53 | 0x5B | 0x5D));
        let mut flags = KEYEVENTF_SCANCODE;
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        unsafe { keybd_event(0, code, flags, 0) };
    }

    #[repr(C)]
    struct KEYBDINPUT {
        vk: u16,
        scan: u16,
        flags: u32,
        time: u32,
        extra: usize,
    }

    /// INPUT is sized for its largest member (MOUSEINPUT); pad to match.
    #[repr(C)]
    struct INPUT {
        kind: u32,
        ki: KEYBDINPUT,
        _pad: [u8; 8],
    }

    #[allow(non_snake_case)]
    extern "system" {
        fn SendInput(count: u32, inputs: *const INPUT, size: i32) -> u32;
    }

    /// Types one character whatever the host keyboard layout is: the phone
    /// already knows the exact character, so AZERTY and symbols come out right.
    fn unicode(cp: u32, down: bool) {
        const KEYEVENTF_UNICODE: u32 = 0x0004;
        let mut buf = [0u16; 2];
        let Some(ch) = char::from_u32(cp) else { return };
        for unit in ch.encode_utf16(&mut buf).iter() {
            let mut flags = KEYEVENTF_UNICODE;
            if !down {
                flags |= KEYEVENTF_KEYUP;
            }
            let input = INPUT {
                kind: 1,
                ki: KEYBDINPUT {
                    vk: 0,
                    scan: *unit,
                    flags,
                    time: 0,
                    extra: 0,
                },
                _pad: [0; 8],
            };
            // SAFETY: one well-formed INPUT, size passed matches the struct.
            unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) };
        }
    }

    pub fn scroll(_dx: i32, dy: i32) {
        unsafe { mouse_event(MOUSEEVENTF_WHEEL, 0, 0, dy as u32, 0) };
    }

    pub fn cursor_normalized() -> (f32, f32) {
        let (tx, ty, tw, th) = target();
        let mut point = POINT { x: 0, y: 0 };
        // SAFETY: GetCursorPos only writes the struct we own.
        let ok = unsafe { GetCursorPos(&mut point) };
        if ok == 0 || tw <= 1 || th <= 1 {
            return (0.5, 0.5);
        }
        let x = (point.x - tx) as f32 / (tw - 1) as f32;
        let y = (point.y - ty) as f32 / (th - 1) as f32;
        (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))
    }

    pub fn lock_state() -> (bool, bool, bool) {
        // GetKeyState reports the toggled state in the low bit. Values above
        // 0x7FFF mean the key is currently down, which is not what we want.
        unsafe {
            (
                GetKeyState(0x14) & 1 != 0, // VK_CAPITAL
                GetKeyState(0x90) & 1 != 0, // VK_NUMLOCK
                GetKeyState(0x91) & 1 != 0, // VK_SCROLL
            )
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn pointer(_x: f32, _y: f32, _buttons: u32, _absolute: bool) {}
    pub fn pointer_relative(_dx: i32, _dy: i32, _buttons: u32) {}
    pub fn key(_scancode: u32, _down: bool) {}
    pub fn scroll(_dx: i32, _dy: i32) {}
    pub fn cursor_normalized() -> (f32, f32) {
        (0.5, 0.5)
    }
    pub fn lock_state() -> (bool, bool, bool) {
        (false, false, false)
    }
    pub fn set_target_rect(_x: i32, _y: i32, _w: i32, _h: i32) {}
    pub fn set_display_index(_index: u32) {}
    pub fn block_input(_enabled: bool) -> Result<(), String> {
        Err("local input blocking is only implemented on Windows".to_string())
    }
    pub fn chord(_modifiers: &[u8], _key: u8) {}
    pub fn tap_key(_vk: u8) {}
    pub fn jiggle_pointer() {}
}
