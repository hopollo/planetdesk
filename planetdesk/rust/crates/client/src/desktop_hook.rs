//! Low-level keyboard hook for the Windows controller.
//!
//! While the Flutter window is in the foreground, Windows handles the Windows
//! key and Alt+Tab itself and never routes them to the app, so the remote PC
//! could not see them. A `WH_KEYBOARD_LL` hook on a dedicated thread captures
//! just those transitions, swallows them locally, and queues them for the Dart
//! side, which forwards them over the session like any other key.
//!
//! Other keys are left alone: Flutter receives them normally and maps them to
//! scancodes, so typing in a local dialog (connection password, for example)
//! keeps working.

#![cfg_attr(not(windows), allow(dead_code))]

#[cfg(windows)]
mod imp {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
    use std::sync::Mutex;
    use std::thread;
    use std::time::{Duration, Instant};

    const WH_KEYBOARD_LL: i32 = 13;
    const HC_ACTION: i32 = 0;
    const WM_KEYDOWN: usize = 0x0100;
    const WM_KEYUP: usize = 0x0101;
    const WM_SYSKEYDOWN: usize = 0x0104;
    const WM_SYSKEYUP: usize = 0x0105;
    const WM_QUIT: u32 = 0x0012;

    const VK_LWIN: u32 = 0x5B;
    const VK_RWIN: u32 = 0x5C;
    const VK_TAB: u32 = 0x09;
    const VK_LMENU: u32 = 0xA4;

    /// Scancode of the Windows key, matching the host's set 1 injection.
    const SCAN_LWIN: u32 = 0x5B;
    /// Right Windows is extended set 1; the E0 prefix keeps it distinct from
    /// the Menu key, which shares the low byte.
    const SCAN_RWIN: u32 = 0xE05C;
    const SCAN_TAB: u32 = 0x0F;
    const SCAN_LALT: u32 = 0x38;
    const VK_NUMLOCK: u32 = 0x90;
    const SCAN_NUMLOCK: u32 = 0x45;
    const LLKHF_EXTENDED: u32 = 0x01;
    const NUMPAD: u32 = planetdesk_core::input::SCAN_NUMPAD;

    /// The window toolkit folds numpad keys into the main row (digits, Enter),
    /// so the hook claims them with their real set 1 scancode instead.
    pub(super) fn numpad_scancode(scan: u32, flags: u32) -> Option<u32> {
        let extended = flags & LLKHF_EXTENDED != 0;
        match (scan, extended) {
            // Numpad 0-9, '.', '-', '+' (or Home/arrows/... with NumLock off).
            (0x47..=0x53, false) => Some(scan | NUMPAD),
            (0x37, false) => Some(scan | NUMPAD), // *
            (0x1C, true) => Some(0xE01C),      // numpad Enter
            (0x35, true) => Some(0xE035),      // numpad /
            _ => None,
        }
    }

    #[repr(C)]
    struct KbdLlHookStruct {
        vk_code: u32,
        scan_code: u32,
        flags: u32,
        time: u32,
        extra_info: usize,
    }

    #[repr(C)]
    struct Msg {
        hwnd: isize,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        point_x: i32,
        point_y: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn SetWindowsHookExW(
            id_hook: i32,
            proc: unsafe extern "system" fn(i32, usize, isize) -> isize,
            hmod: isize,
            thread_id: u32,
        ) -> isize;
        fn CallNextHookEx(hook: isize, code: i32, w_param: usize, l_param: isize) -> isize;
        fn UnhookWindowsHookEx(hook: isize) -> i32;
        fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
        fn PostThreadMessageW(thread_id: u32, msg: u32, w_param: usize, l_param: isize) -> i32;
        fn GetForegroundWindow() -> isize;
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        fn GetAsyncKeyState(vk: i32) -> i16;
        fn GetModuleHandleW(name: *const u16) -> isize;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThreadId() -> u32;
    }

    /// `(scancode << 1) | down`, read once per frame by the Flutter side.
    static EVENTS: Mutex<VecDeque<i32>> = Mutex::new(VecDeque::new());
    static STARTED: AtomicBool = AtomicBool::new(false);
    static THREAD_ID: AtomicU32 = AtomicU32::new(0);
    static HOOK: AtomicIsize = AtomicIsize::new(0);
    /// Left Alt is swallowed too, so the queue holds `Alt, Tab` in the order
    /// the user pressed them instead of racing Flutter's own key events.
    static ALT_DOWN: AtomicBool = AtomicBool::new(false);

    fn push(scancode: u32, down: bool) {
        let packed = ((scancode & 0x1FFFF) << 1) as i32 | i32::from(down);
        if let Ok(mut events) = EVENTS.lock() {
            // A stuck key or a burst cannot grow this without bound.
            if events.len() >= 64 {
                events.pop_front();
            }
            events.push_back(packed);
        }
    }

    /// True while a window of this process owns the foreground. The hook is
    /// global, but it must stay invisible whenever another app is in front.
    unsafe fn app_focused() -> bool {
        let hwnd = GetForegroundWindow();
        if hwnd == 0 {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        pid == std::process::id()
    }

    unsafe fn alt_down() -> bool {
        ALT_DOWN.load(Ordering::SeqCst) || (GetAsyncKeyState(VK_LMENU as i32) as u16 & 0x8000) != 0
    }

    unsafe extern "system" fn keyboard_proc(code: i32, w_param: usize, l_param: isize) -> isize {
        if code == HC_ACTION && l_param != 0 {
            let info = &*(l_param as *const KbdLlHookStruct);
            let down = w_param == WM_KEYDOWN || w_param == WM_SYSKEYDOWN;
            let up = w_param == WM_KEYUP || w_param == WM_SYSKEYUP;
            if (down || up) && app_focused() {
                match info.vk_code {
                    VK_LWIN => {
                        push(SCAN_LWIN, down);
                        return 1;
                    }
                    VK_RWIN => {
                        push(SCAN_RWIN, down);
                        return 1;
                    }
                    // Left Alt is claimed so Alt+Tab arrives as one ordered
                    // pair. Right Alt (AltGr) still types accented characters.
                    VK_LMENU => {
                        ALT_DOWN.store(down, Ordering::SeqCst);
                        push(SCAN_LALT, down);
                        return 1;
                    }
                    VK_TAB if alt_down() => {
                        push(SCAN_TAB, down);
                        return 1;
                    }
                    // NumLock: forward so the host's state matches, but let
                    // the local LED toggle too.
                    VK_NUMLOCK => push(SCAN_NUMLOCK, down),
                    _ => {
                        if let Some(scan) = numpad_scancode(info.scan_code, info.flags) {
                            push(scan, down);
                            return 1;
                        }
                    }
                }
            }
        }
        CallNextHookEx(0, code, w_param, l_param)
    }

    fn run() {
        // SAFETY: every call below is a plain Win32 call from the hook thread;
        // the hook procedure only touches the statics declared above.
        unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            let hook = SetWindowsHookExW(WH_KEYBOARD_LL, keyboard_proc, module, 0);
            HOOK.store(hook, Ordering::SeqCst);
            THREAD_ID.store(GetCurrentThreadId(), Ordering::SeqCst);
            if hook != 0 {
                let mut msg: Msg = std::mem::zeroed();
                // The hook runs during message dispatch; there is nothing to
                // translate, so the loop only keeps this thread alive.
                while GetMessageW(&mut msg, 0, 0, 0) > 0 {}
                UnhookWindowsHookEx(hook);
            }
            HOOK.store(0, Ordering::SeqCst);
            THREAD_ID.store(0, Ordering::SeqCst);
            STARTED.store(false, Ordering::SeqCst);
        }
    }

    pub fn start() -> i32 {
        if STARTED.swap(true, Ordering::SeqCst) {
            return 1;
        }
        if let Ok(mut events) = EVENTS.lock() {
            events.clear();
        }
        ALT_DOWN.store(false, Ordering::SeqCst);
        match thread::Builder::new().name("pd-keyhook".into()).spawn(run) {
            Ok(_) => {}
            Err(_) => {
                STARTED.store(false, Ordering::SeqCst);
                return 0;
            }
        }
        // Stop and poll need the thread id; wait briefly for the hook to
        // install so a quick session open/close cannot leak the thread.
        let deadline = Instant::now() + Duration::from_millis(500);
        while THREAD_ID.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        if HOOK.load(Ordering::SeqCst) == 0 {
            STARTED.store(false, Ordering::SeqCst);
            return 0;
        }
        1
    }

    pub fn stop() -> i32 {
        if !STARTED.swap(false, Ordering::SeqCst) {
            return 1;
        }
        ALT_DOWN.store(false, Ordering::SeqCst);
        let thread_id = THREAD_ID.load(Ordering::SeqCst);
        if thread_id != 0 {
            // SAFETY: posts WM_QUIT to the hook thread's message loop.
            unsafe { PostThreadMessageW(thread_id, WM_QUIT, 0, 0) };
        }
        1
    }

    pub fn poll(out: *mut i32, cap: i32) -> i32 {
        if out.is_null() || cap <= 0 {
            return 0;
        }
        let Ok(mut events) = EVENTS.lock() else {
            return 0;
        };
        let mut n = 0usize;
        while n < cap as usize {
            let Some(value) = events.pop_front() else {
                break;
            };
            // SAFETY: `out` is a caller-owned buffer of at least `cap` i32s.
            unsafe { *out.add(n) = value };
            n += 1;
        }
        n as i32
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn start() -> i32 {
        0
    }
    pub fn stop() -> i32 {
        0
    }
    pub fn poll(_out: *mut i32, _cap: i32) -> i32 {
        0
    }
}

/// Installs the keyboard hook. Idempotent; returns 1 when it is active.
#[no_mangle]
pub extern "C" fn pd_hotkey_start() -> i32 {
    imp::start()
}

/// Removes the keyboard hook.
#[no_mangle]
pub extern "C" fn pd_hotkey_stop() -> i32 {
    imp::stop()
}

/// Drains captured transitions into `out`, packed as `(scancode << 1) | down`.
/// Returns the number of i32 values written.
///
/// # Safety
/// `out` must point to at least `cap` writable `i32` values.
#[no_mangle]
pub unsafe extern "C" fn pd_hotkey_poll(out: *mut i32, cap: i32) -> i32 {
    imp::poll(out, cap)
}

#[cfg(all(test, windows))]
mod tests {
    use super::imp::numpad_scancode;
    const N: u32 = planetdesk_core::input::SCAN_NUMPAD;

    #[test]
    fn numpad_keys_keep_their_own_scancodes() {
        assert_eq!(numpad_scancode(0x52, 0), Some(0x52 | N)); // 0
        assert_eq!(numpad_scancode(0x4F, 0), Some(0x4F | N)); // 1
        assert_eq!(numpad_scancode(0x49, 0), Some(0x49 | N)); // 9
        assert_eq!(numpad_scancode(0x53, 0), Some(0x53 | N)); // .
        assert_eq!(numpad_scancode(0x4A, 0), Some(0x4A | N)); // -
        assert_eq!(numpad_scancode(0x4E, 0), Some(0x4E | N)); // +
        assert_eq!(numpad_scancode(0x37, 0), Some(0x37 | N)); // *
        assert_eq!(numpad_scancode(0x35, 1), Some(0xE035)); // /
        assert_eq!(numpad_scancode(0x1C, 1), Some(0xE01C)); // Enter
    }

    #[test]
    fn main_block_keys_are_left_alone() {
        assert_eq!(numpad_scancode(0x1C, 0), None); // main Enter
        assert_eq!(numpad_scancode(0x47, 1), None); // dedicated Home
        assert_eq!(numpad_scancode(0x4B, 1), None); // arrow left
        assert_eq!(numpad_scancode(0x02, 0), None); // top-row 1
    }
}
