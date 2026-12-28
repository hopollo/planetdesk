//! C ABI consumed by the Flutter app through `dart:ffi`.

use crate::{Client, DeviceList};
use planetdesk_protocol::{v1, Envelope};
use std::ffi::CStr;
use std::os::raw::c_char;

/// Reads a caller-owned C string, treating null as an empty string.
fn read_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .unwrap_or_default()
        .to_string()
}

/// Opaque handle owned by Dart; must be released with `pd_stop`.
#[no_mangle]
pub extern "C" fn pd_start(addr: *const c_char) -> *mut Client {
    #[cfg(target_os = "android")]
    crate::android_log::init();
    if addr.is_null() {
        return std::ptr::null_mut();
    }
    let addr = match unsafe { CStr::from_ptr(addr) }.to_str() {
        Ok(s) => s.to_string(),
        Err(_) => return std::ptr::null_mut(),
    };
    Box::into_raw(Box::new(Client::start(addr)))
}

/// Connects with a LAN address plus the account relay as the off-LAN path.
///
/// The direct path is tried first and wins whenever the host is reachable, so
/// passing the credentials costs nothing on the LAN. Any null or empty string
/// disables the fallback, which makes this equivalent to [`pd_start`].
///
/// `project` is ignored: the relay replaced the Firestore mailbox, which was the
/// only thing that needed a project id. It stays in the signature so the
/// existing Dart bindings keep working unchanged.
///
/// The token is the Firebase ID token for `uid`, and `device_id` is the host's
/// advertised id, which the relay routes and the app already has.
#[no_mangle]
pub extern "C" fn pd_start_remote(
    addr: *const c_char,
    _project: *const c_char,
    uid: *const c_char,
    device_id: *const c_char,
    id_token: *const c_char,
) -> *mut Client {
    #[cfg(target_os = "android")]
    crate::android_log::init();
    if addr.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(addr) = (unsafe { CStr::from_ptr(addr) }).to_str() else {
        return std::ptr::null_mut();
    };
    let read = |ptr: *const c_char| -> String {
        if ptr.is_null() {
            return String::new();
        }
        unsafe { CStr::from_ptr(ptr) }
            .to_str()
            .unwrap_or_default()
            .to_string()
    };
    let creds = crate::RemoteCredentials {
        uid: read(uid),
        device_id: read(device_id),
        id_token: read(id_token),
    };
    let usable = !creds.uid.is_empty() && !creds.device_id.is_empty() && !creds.id_token.is_empty();
    if usable && crate::auth_token().is_none() {
        crate::set_auth_token(&creds.id_token);
    }
    Box::into_raw(Box::new(Client::start_with_remote(
        addr.to_string(),
        usable.then_some(creds),
    )))
}

/// Connects to one of this account's PCs through the relay, with the same
/// LAN-first behaviour as [`pd_start_remote`].
///
/// This is the phone's dial entry point: the relay address comes from
/// `pd_set_relay`, `device_id` is the host's stable relay id, and `id_token` is
/// its Firebase token. Any empty field disables the relay path and leaves the
/// direct connection, which is what a LAN-only or unsigned-in card needs.
#[no_mangle]
pub extern "C" fn pd_device_dial(
    addr: *const c_char,
    uid: *const c_char,
    device_id: *const c_char,
    id_token: *const c_char,
) -> *mut Client {
    #[cfg(target_os = "android")]
    crate::android_log::init();
    if addr.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(addr) = (unsafe { CStr::from_ptr(addr) }).to_str() else {
        return std::ptr::null_mut();
    };
    let creds = crate::RemoteCredentials {
        uid: read_string(uid),
        device_id: read_string(device_id),
        id_token: read_string(id_token),
    };
    let usable = !creds.uid.is_empty() && !creds.device_id.is_empty() && !creds.id_token.is_empty();
    if usable && crate::auth_token().is_none() {
        crate::set_auth_token(&creds.id_token);
    }
    Box::into_raw(Box::new(Client::start_with_remote(
        addr.to_string(),
        usable.then_some(creds),
    )))
}

/// Starts the push-only account device list. The relay re-sends it on every
/// change, so the phone reads [`pd_devices_poll`] instead of a database.
///
/// Returns an opaque handle owned by Dart and released with
/// [`pd_devices_stop`]. An empty relay or token leaves the list idle until
/// [`pd_devices_set_token`] supplies one.
#[no_mangle]
pub extern "C" fn pd_devices_start(
    relay: *const c_char,
    uid: *const c_char,
    id_token: *const c_char,
) -> *mut DeviceList {
    #[cfg(target_os = "android")]
    crate::android_log::init();
    Box::into_raw(Box::new(DeviceList::start(
        read_string(relay),
        read_string(uid),
        read_string(id_token),
    )))
}

/// Copies the newest device-list JSON into `buf` and returns its length.
///
/// Returns 0 when nothing changed since the last successful copy, and a
/// negative "bytes needed" when `buf` is too small. The JSON shape is
/// `{"seq":1,"live":true,"error":null,"list":[...]}`.
#[no_mangle]
pub extern "C" fn pd_devices_poll(list: *mut DeviceList, buf: *mut c_char, cap: usize) -> i32 {
    if list.is_null() || buf.is_null() || cap == 0 {
        return -1;
    }
    let list = unsafe { &mut *list };
    let changed = match list.changed_json() {
        Ok(changed) => changed,
        Err(_) => return -1,
    };
    let Some((seq, text)) = changed else {
        return 0;
    };
    if text.len() + 1 > cap {
        return -(text.len() as i32 + 1);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), buf as *mut u8, text.len());
        *buf.add(text.len()) = 0;
    }
    list.mark_seen(seq);
    text.len() as i32
}

/// Replaces the Firebase ID token used by the device list, reconnecting only
/// when it actually changed. Returns 1 when the handle accepted it.
#[no_mangle]
pub extern "C" fn pd_devices_set_token(list: *mut DeviceList, id_token: *const c_char) -> i32 {
    let Some(list) = (unsafe { list.as_ref() }) else {
        return 0;
    };
    list.set_token(&read_string(id_token));
    1
}

/// Asks the relay for the current list again. The reply arrives through
/// [`pd_devices_poll`].
#[no_mangle]
pub extern "C" fn pd_devices_refresh(list: *mut DeviceList) -> i32 {
    let Some(list) = (unsafe { list.as_ref() }) else {
        return 0;
    };
    list.refresh();
    1
}

/// Renames one device of the signed-in account. Returns 1 when queued.
#[no_mangle]
pub extern "C" fn pd_devices_rename(
    list: *mut DeviceList,
    id: *const c_char,
    name: *const c_char,
) -> i32 {
    let Some(list) = (unsafe { list.as_ref() }) else {
        return 0;
    };
    i32::from(list.rename(&read_string(id), &read_string(name)))
}

/// Drops a stale device from the account registry. Returns 1 when queued.
#[no_mangle]
pub extern "C" fn pd_devices_forget(list: *mut DeviceList, id: *const c_char) -> i32 {
    let Some(list) = (unsafe { list.as_ref() }) else {
        return 0;
    };
    i32::from(list.forget(&read_string(id)))
}

/// Asks the relay to wake a sleeping device through another online host of the
/// same account on its LAN. Returns 1 when the request was queued.
#[no_mangle]
pub extern "C" fn pd_devices_wake(list: *mut DeviceList, id: *const c_char) -> i32 {
    let Some(list) = (unsafe { list.as_ref() }) else {
        return 0;
    };
    i32::from(list.wake(&read_string(id)))
}

/// Stops the subscription and releases the handle.
#[no_mangle]
pub extern "C" fn pd_devices_stop(list: *mut DeviceList) {
    if list.is_null() {
        return;
    }
    unsafe { drop(Box::from_raw(list)) };
}

/// Sets the account token sent in the Hello. Call before pd_start; an empty
/// or null token clears it.
#[no_mangle]
pub extern "C" fn pd_set_auth_token(token: *const c_char) -> i32 {
    if token.is_null() {
        crate::set_auth_token("");
        return 0;
    }
    match unsafe { CStr::from_ptr(token) }.to_str() {
        Ok(text) => {
            crate::set_auth_token(text);
            1
        }
        Err(_) => 0,
    }
}

/// Sets the optional host connection password sent in the Hello. Call before
/// pd_start; an empty or null password clears it.
#[no_mangle]
pub extern "C" fn pd_set_access_password(password: *const c_char) -> i32 {
    if password.is_null() {
        crate::set_access_password("");
        return 0;
    }
    match unsafe { CStr::from_ptr(password) }.to_str() {
        Ok(text) => {
            crate::set_access_password(text);
            1
        }
        Err(_) => 0,
    }
}

/// Sets the assisted-attendance credentials sent in the Hello: the host's
/// nine-digit device ID and the one-time code it is showing. Call before
/// pd_start. A null or empty argument clears both, so a later ordinary
/// connect can never carry an old code.
#[no_mangle]
pub extern "C" fn pd_set_assist(device_id: *const c_char, code: *const c_char) -> i32 {
    let id = if device_id.is_null() {
        String::new()
    } else {
        match unsafe { CStr::from_ptr(device_id) }.to_str() {
            Ok(text) => text.to_string(),
            Err(_) => return 0,
        }
    };
    let code = if code.is_null() {
        String::new()
    } else {
        match unsafe { CStr::from_ptr(code) }.to_str() {
            Ok(text) => text.to_string(),
            Err(_) => return 0,
        }
    };
    crate::set_assist(&id, &code);
    1
}

/// Sets the signaling relay used for assistance across the internet, e.g.
/// `relay.example.com:47821`. Call before `pd_start`. A null or empty argument
/// clears it, falling back to the `PD_RELAY` environment variable if present.
#[no_mangle]
pub extern "C" fn pd_set_relay(address: *const c_char) -> i32 {
    if address.is_null() {
        crate::set_relay("");
        return 1;
    }
    match unsafe { CStr::from_ptr(address) }.to_str() {
        Ok(text) => {
            crate::set_relay(text);
            1
        }
        Err(_) => 0,
    }
}

/// Pins the host's LAN certificate, as the SHA-256 hex the account device list
/// published (`lan_cert_hash`). Call before `pd_start` when the card has a LAN
/// address; without a pin the direct path is refused and the session uses the
/// relay. A null, empty or malformed value clears the pin and returns 0.
#[no_mangle]
pub extern "C" fn pd_set_lan_pin(hash: *const c_char) -> i32 {
    if hash.is_null() {
        crate::set_lan_pin("");
        return 0;
    }
    match unsafe { CStr::from_ptr(hash) }.to_str() {
        Ok(text) => {
            crate::set_lan_pin(text);
            crate::lan_pin().is_some() as i32
        }
        Err(_) => {
            crate::set_lan_pin("");
            0
        }
    }
}

/// Sets the name sent to the host when connecting, e.g. the phone's model.
/// Call before pd_start; returns 1 when the name was accepted.
#[no_mangle]
pub extern "C" fn pd_set_client_name(name: *const c_char) -> i32 {
    if name.is_null() {
        return 0;
    }
    match unsafe { CStr::from_ptr(name) }.to_str() {
        Ok(text) if !text.trim().is_empty() => {
            crate::set_client_name(text);
            1
        }
        _ => 0,
    }
}

#[no_mangle]
pub extern "C" fn pd_stop(client: *mut Client) {
    if client.is_null() {
        return;
    }
    unsafe { drop(Box::from_raw(client)) };
}

/// Copies the newest frame into `out` (RGBA8).
///
/// Returns 1 when a frame was copied, 0 when nothing is available yet, and
/// -1 when the buffer is too small (call again with `pd_frame_size`).
#[no_mangle]
pub extern "C" fn pd_poll_frame(
    client: *mut Client,
    out: *mut u8,
    cap: usize,
    width: *mut u32,
    height: *mut u32,
    seq: *mut u64,
) -> i32 {
    if client.is_null() || out.is_null() || width.is_null() || height.is_null() {
        return -1;
    }
    let client = unsafe { &*client };
    let shared = client.shared();
    // Take a handle under the lock, then copy outside it. The pixel copy is
    // several megabytes; doing it under the lock blocked the decode thread
    // from publishing the next picture.
    let frame = {
        let guard = crate::lock_shared(&shared);
        guard.frame.clone()
    };
    let Some(frame) = frame else {
        return 0;
    };
    let need = frame.rgba.len();
    if cap < need {
        return -1;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(frame.rgba.as_ptr(), out, need);
        *width = frame.width;
        *height = frame.height;
        if !seq.is_null() {
            *seq = frame.seq;
        }
    }
    1
}

/// Bytes needed for the newest frame, or 0 when no frame has arrived.
#[no_mangle]
pub extern "C" fn pd_frame_size(client: *mut Client) -> usize {
    if client.is_null() {
        return 0;
    }
    let client = unsafe { &*client };
    let shared = client.shared();
    let size = crate::lock_shared(&shared)
        .frame
        .as_ref()
        .map(|f| f.rgba.len())
        .unwrap_or(0);
    size
}

/// Drains queued audio (interleaved i16) into `out`, up to `cap` samples.
///
/// Returns the sample count copied (0 when nothing is queued) or -1 on bad
/// arguments. Format comes from `pd_status` (`audio_rate`, `audio_channels`).
#[no_mangle]
pub extern "C" fn pd_audio_read(client: *mut Client, out: *mut i16, cap: usize) -> i32 {
    if client.is_null() || out.is_null() {
        return -1;
    }
    let client = unsafe { &*client };
    let shared = client.shared();
    let mut guard = crate::lock_shared(&shared);
    // Whole frames only, so stereo channels never swap sides.
    let ch = (guard.audio_channels as usize).max(1);
    let Some(pcm) = guard.audio.as_mut() else {
        return 0;
    };
    let n = pcm.len().min(cap) / ch * ch;
    if n == 0 {
        return 0;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(pcm.as_ptr(), out, n);
    }
    pcm.drain(..n);
    n as i32
}

/// Enables or disables host system-audio streaming (1 = on, 0 = off).
#[no_mangle]
pub extern "C" fn pd_audio_control(client: *mut Client, enabled: i32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    if client.set_audio(enabled != 0) {
        1
    } else {
        0
    }
}

/// Starts recording the session to the MP4 file at `path`.
/// Returns 1 when started, 0 when it could not start, -1 on bad arguments.
#[no_mangle]
pub extern "C" fn pd_recording_start(client: *mut Client, path: *const c_char) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    if path.is_null() {
        return -1;
    }
    let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else {
        return -1;
    };
    if path.trim().is_empty() {
        return -1;
    }
    match client.recording().start(path.to_string()) {
        Ok(()) => 1,
        Err(_) => 0,
    }
}

/// Stops recording and finalizes the MP4. Returns 1 when a file was written,
/// 0 when nothing was recording, and -1 when finalizing failed.
#[no_mangle]
pub extern "C" fn pd_recording_stop(client: *mut Client) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    match client.recording().stop() {
        Ok(Some(_)) => 1,
        Ok(None) => 0,
        Err(_) => -1,
    }
}

/// Minimal JSON string escaping for status payloads.
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// One directory listing as JSON.
fn listing_json(list: &crate::FileListing) -> String {
    let entries: Vec<String> = list
        .entries
        .iter()
        .map(|e| {
            format!(
                "{{\"name\":{},\"path\":{},\"dir\":{},\"size\":{},\"mtime\":{}}}",
                json_string(&e.name),
                json_string(&e.path),
                e.is_dir,
                e.size,
                e.mtime
            )
        })
        .collect();
    format!(
        "{{\"path\":{},\"error\":{},\"entries\":[{}]}}",
        json_string(&list.path),
        json_string(&list.error),
        entries.join(",")
    )
}

/// Bytes the newest listing needs, including the terminator; 0 when there is
/// none yet. Lets Dart size its buffer instead of guessing.
#[no_mangle]
pub extern "C" fn pd_file_listing_len(client: *mut Client) -> i32 {
    if client.is_null() {
        return 0;
    }
    let client = unsafe { &*client };
    let shared = client.shared();
    let guard = crate::lock_shared(&shared);
    match guard.file_list.as_ref() {
        Some(list) => listing_json(list).len() as i32 + 1,
        None => 0,
    }
}

/// Copies the newest listing JSON into `buf` and returns its length, or -1.
#[no_mangle]
pub extern "C" fn pd_file_listing(client: *mut Client, buf: *mut c_char, cap: usize) -> i32 {
    if client.is_null() || buf.is_null() {
        return -1;
    }
    let client = unsafe { &*client };
    let shared = client.shared();
    let guard = crate::lock_shared(&shared);
    let Some(list) = guard.file_list.as_ref() else {
        return 0;
    };
    let text = listing_json(list);
    if text.len() + 1 > cap {
        return -(text.len() as i32 + 1);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), buf as *mut u8, text.len());
        *buf.add(text.len()) = 0;
    }
    text.len() as i32
}

/// The host's windows as a JSON array, front to back.
fn windows_json(windows: &[crate::WindowRow]) -> String {
    let rows: Vec<String> = windows
        .iter()
        .map(|w| {
            format!(
                "{{\"id\":{},\"title\":{},\"app\":{},\"width\":{},\"height\":{},\"minimized\":{}}}",
                w.id,
                json_string(&w.title),
                json_string(&w.app),
                w.width,
                w.height,
                w.minimized
            )
        })
        .collect();
    format!("[{}]", rows.join(","))
}

/// Asks the host for its windows. `stats.window_lists` counts the replies.
#[no_mangle]
pub extern "C" fn pd_list_windows(client: *mut Client) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    i32::from(client.list_windows())
}

/// Streams the window `id` from the list; 0 goes back to the whole screen.
#[no_mangle]
pub extern "C" fn pd_select_window(client: *mut Client, id: u32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    i32::from(client.select_window(id))
}

/// Bytes the newest window list needs, including the terminator.
#[no_mangle]
pub extern "C" fn pd_window_list_len(client: *mut Client) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return 0;
    };
    let shared = client.shared();
    let guard = crate::lock_shared(&shared);
    windows_json(&guard.stats.windows).len() as i32 + 1
}

/// Copies the window list JSON into `buf`; returns its length, -1 on bad
/// arguments, or minus the needed size when `cap` is too small.
#[no_mangle]
pub extern "C" fn pd_window_list(client: *mut Client, buf: *mut c_char, cap: usize) -> i32 {
    if buf.is_null() {
        return -1;
    }
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    let shared = client.shared();
    let text = windows_json(&crate::lock_shared(&shared).stats.windows);
    if text.len() + 1 > cap {
        return -(text.len() as i32 + 1);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), buf as *mut u8, text.len());
        *buf.add(text.len()) = 0;
    }
    text.len() as i32
}

#[cfg(test)]
mod window_json_tests {
    use super::*;

    #[test]
    fn titles_are_escaped() {
        let json = windows_json(&[crate::WindowRow {
            id: 3,
            title: "a \"b\" \\ c".into(),
            app: "notepad".into(),
            width: 800,
            height: 600,
            minimized: true,
        }]);
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value[0]["title"], "a \"b\" \\ c");
        assert_eq!(value[0]["id"], 3);
        assert_eq!(value[0]["minimized"], true);
        assert_eq!(windows_json(&[]), "[]");
    }
}

/// Writes a JSON status blob into `buf`; returns its length or -1.
#[no_mangle]
pub extern "C" fn pd_status(client: *mut Client, buf: *mut c_char, cap: usize) -> i32 {
    if client.is_null() || buf.is_null() {
        return -1;
    }
    let client = unsafe { &*client };
    let shared = client.shared();
    let recording = client.recording().status();
    let guard = crate::lock_shared(&shared);
    let displays: Vec<String> = guard
        .stats
        .displays
        .iter()
        .map(|d| {
            format!(
                "{{\"index\":{},\"name\":{},\"device_name\":{},\"virtual\":{},\"width\":{},\"height\":{},\"primary\":{}}}",
                d.index,
                json_string(&d.name),
                json_string(&d.device_name),
                d.virtual_display,
                d.width,
                d.height,
                d.primary
            )
        })
        .collect();
    let json = format!(
        "{{\"connected\":{},\"transport\":{},\"schedule_active\":{},\"schedule_deadline_unix_s\":{},\"schedule_action\":{},\"mic_supported\":{},\"mic_ready\":{},\"mic_error\":{},\"fps\":{:.1},\"kbps\":{},\"rtt_ms\":{:.2},\"frames\":{},\"width\":{},\"height\":{},\"display_index\":{},\"displays\":[{}],\"virtual_active\":{},\"virtual_supported\":{},\"virtual_error\":{},\"cursor_x\":{:.4},\"cursor_y\":{:.4},\"caps_lock\":{},\"num_lock\":{},\"scroll_lock\":{},\"clipboard_rev\":{},\"clipboard\":{},\"clipboard_image_rev\":{},\"clipboard_image_len\":{},\"clipboard_files_rev\":{},\"audio_rate\":{},\"audio_channels\":{},\"audio_chunks\":{},\"audio_rms\":{:.0},\"file_list\":{},\"file_chunk\":{},\"file_written\":{},\"file_lists\":{},\"file_rx\":{},\"file_tx\":{},\"file_chunks\":{},\"file_writes\":{},\"decoder\":{},\"hw_decode\":{},\"video_w\":{},\"video_h\":{},\"dropped\":{},\"recording\":{},\"recording_path\":{},\"recording_error\":{},\"recording_secs\":{:.1},\"error\":{},\"view_only\":{},\"handed_over\":{},\"control_pending\":{},\"control_request_id\":{},\"control_request\":{},\"control_message\":{},\"window_supported\":{},\"window_id\":{},\"window_selected\":{},\"window_status\":{},\"window_status_rev\":{},\"window_lists\":{}}}",
        guard.connected,
        json_string(&guard.stats.transport),
        guard.stats.schedule_active,
        guard.stats.schedule_deadline_unix_s,
        guard.stats.schedule_action,
        guard.stats.mic_supported,
        guard.stats.mic_ready,
        json_string(&guard.stats.mic_error),
        guard.stats.fps,
        guard.stats.kbps,
        guard.stats.rtt_ms(),
        guard.stats.frames,
        guard.stats.width,
        guard.stats.height,
        guard.stats.display_index,
        displays.join(","),
        guard.stats.virtual_display_active,
        guard.stats.virtual_display_supported,
        json_string(&guard.stats.virtual_display_error),
        if guard.stats.has_cursor {
            guard.stats.cursor_x
        } else {
            -1.0
        },
        if guard.stats.has_cursor {
            guard.stats.cursor_y
        } else {
            -1.0
        },
        guard.stats.caps_lock,
        guard.stats.num_lock,
        guard.stats.scroll_lock,
        guard.stats.clipboard_rev,
        match guard.stats.clipboard.as_ref() {
            Some(t) => json_string(t),
            None => "null".to_string(),
        },
        guard.stats.clipboard_image_rev,
        match guard.stats.clipboard_image.as_ref() {
            Some(png) => png.len() as i64,
            None => -1,
        },
        guard.stats.clipboard_files_rev,
        guard.audio_rate,
        guard.audio_channels,
        guard.audio_chunks,
        guard.audio_rms,
        // The listing itself travels through pd_file_listing: a folder with a
        // few hundred files is far bigger than this blob, and a truncated status
        // silently froze every file operation.
        "null",
        match guard.file_chunk.as_ref() {
            Some(c) => format!(
                "{{\"path\":{},\"offset\":{},\"total\":{},\"len\":{},\"eof\":{},\"error\":{}}}",
                json_string(&c.path),
                c.offset,
                c.total,
                c.data.len(),
                c.eof,
                json_string(&c.error)
            ),
            None => "null".to_string(),
        },
        match guard.file_written.as_ref() {
            Some(w) => format!(
                "{{\"path\":{},\"offset\":{},\"written\":{},\"error\":{}}}",
                json_string(&w.path),
                w.offset,
                w.written,
                json_string(&w.error)
            ),
            None => "null".to_string(),
        },
        guard.file_lists,
        guard.file_rx,
        guard.file_tx,
        guard.file_chunks,
        guard.file_writes,
        json_string(&guard.decoder),
        guard.hw_decode,
        guard.video_w,
        guard.video_h,
        guard.stats.dropped,
        recording.active,
        json_string(&recording.path),
        json_string(&recording.error),
        recording.elapsed_secs,
        match guard.error.as_ref() {
            Some(e) => format!("\"{}\"", crate::public_error(e).replace('"', "'")),
            None => "null".to_string(),
        },
        guard.view_only,
        guard.handed_over,
        guard.control_pending,
        guard.control_request_id,
        json_string(&guard.control_request),
        json_string(&guard.control_message),
        guard.stats.window_supported,
        guard.stats.window_id,
        guard.stats.req_window_id,
        json_string(&guard.stats.window_status),
        guard.stats.window_status_rev,
        guard.stats.window_lists
    );
    let bytes = json.as_bytes();
    if bytes.len() + 1 > cap {
        return -1;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, bytes.len());
        *buf.add(bytes.len()) = 0;
    }
    bytes.len() as i32
}
/// Moves the remote pointer. `x`/`y` are normalized to the captured surface.
#[no_mangle]
pub extern "C" fn pd_pointer(client: *mut Client, x: f32, y: f32, buttons: u32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    let env = Envelope {
        seq: 0,
        body: Some(v1::envelope::Body::InputPointer(v1::InputPointer {
            x,
            y,
            buttons,
            absolute: true,
            modifiers: 0,
            relative: false,
            move_dx: 0,
            move_dy: 0,
        })),
    };
    if client.send(env) {
        1
    } else {
        0
    }
}

/// Broadcasts a discovery probe and writes the replies as a JSON array into
/// `buf`; returns the length, or -1 when `buf` is null or too small.
///
/// Blocking for up to `timeout_ms`, so call it off the UI isolate.
#[no_mangle]
pub extern "C" fn pd_discover(buf: *mut c_char, cap: usize, timeout_ms: u32) -> i32 {
    if buf.is_null() || cap == 0 {
        return -1;
    }
    let timeout = std::time::Duration::from_millis(timeout_ms.max(50) as u64);
    let hosts = planetdesk_core::discovery::scan(timeout);
    let json = match serde_json::to_vec(&hosts) {
        Ok(v) => v,
        Err(_) => return -1,
    };
    if json.len() + 1 > cap {
        return -1;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(json.as_ptr(), buf as *mut u8, json.len());
        *buf.add(json.len()) = 0;
    }
    json.len() as i32
}

/// Sends a keyboard transition by PC scancode (set 1).
#[no_mangle]
pub extern "C" fn pd_key(client: *mut Client, scancode: u32, down: i32, modifiers: u32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    let env = Envelope {
        seq: 0,
        body: Some(v1::envelope::Body::InputKey(v1::InputKey {
            scancode,
            down: down != 0,
            modifiers,
            text: String::new(),
        })),
    };
    if client.send(env) {
        1
    } else {
        0
    }
}

/// Moves the remote pointer by a relative delta in mouse units, for game
/// pointer-lock. Unlike [`pd_pointer`] the motion is not absolute: the host
/// injects a bare MOVE, so an FPS camera turns without the cursor snapping.
#[no_mangle]
pub extern "C" fn pd_pointer_relative(client: *mut Client, dx: i32, dy: i32, buttons: u32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    let env = Envelope {
        seq: 0,
        body: Some(v1::envelope::Body::InputPointer(v1::InputPointer {
            x: 0.0,
            y: 0.0,
            buttons,
            absolute: false,
            modifiers: 0,
            relative: true,
            move_dx: dx,
            move_dy: dy,
        })),
    };
    if client.send(env) {
        1
    } else {
        0
    }
}

/// Scrolls by wheel deltas; one notch is 120 units, matching Windows.
#[no_mangle]
pub extern "C" fn pd_scroll(client: *mut Client, dx: i32, dy: i32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    let env = Envelope {
        seq: 0,
        body: Some(v1::envelope::Body::InputScroll(v1::InputScroll { dx, dy })),
    };
    if client.send(env) {
        1
    } else {
        0
    }
}

/// Sends `len` samples of 48 kHz mono 16-bit microphone PCM. `len == 0`
/// (or a null pointer) stops the microphone on the host.
#[no_mangle]
pub extern "C" fn pd_mic_audio(client: *mut Client, pcm: *const i16, len: usize) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    let ok = if pcm.is_null() || len == 0 {
        client.mic_stop()
    } else {
        let samples = unsafe { std::slice::from_raw_parts(pcm, len) };
        client.mic_pcm(samples)
    };
    if ok {
        0
    } else {
        -2
    }
}

/// Sends one physical gamepad snapshot: XInput button bitmask, 0..255
/// triggers, -32768..32767 stick axes and the virtual pad index.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn pd_gamepad(
    client: *mut Client,
    index: u32,
    buttons: u32,
    left_trigger: u32,
    right_trigger: u32,
    thumb_lx: i32,
    thumb_ly: i32,
    thumb_rx: i32,
    thumb_ry: i32,
) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    if client.gamepad(
        index,
        buttons,
        left_trigger,
        right_trigger,
        thumb_lx,
        thumb_ly,
        thumb_rx,
        thumb_ry,
    ) {
        1
    } else {
        0
    }
}

/// Asks the host for input control while connected as a view-only viewer.
#[no_mangle]
pub extern "C" fn pd_request_control(client: *mut Client) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    i32::from(client.request_control())
}

/// Accepts or declines a viewer's handover request. `request_id` 0 means the
/// prompt currently shown in `pd_status`.
#[no_mangle]
pub extern "C" fn pd_respond_control(client: *mut Client, request_id: u64, accept: i32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    i32::from(client.respond_control(request_id, accept != 0))
}

/// Dismisses the last control result message shown to the user.
#[no_mangle]
pub extern "C" fn pd_clear_control_message(client: *mut Client) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    client.clear_control_message();
    1
}

/// Live capture reconfiguration used by the quality and fps steppers.
#[no_mangle]
pub extern "C" fn pd_set_quality(client: *mut Client, fps: u32, bitrate_kbps: u32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    let shared = client.shared();
    {
        let mut s = crate::lock_shared(&shared);
        s.stats.req_fps = fps;
        s.stats.req_kbps = bitrate_kbps;
        // The first capture request of a link carries these values; a queued
        // update would only make the host start its encoder twice.
        if !s.connected {
            return 1;
        }
    }
    let env = Envelope {
        seq: 0,
        body: Some(v1::envelope::Body::CaptureUpdate(v1::CaptureUpdate {
            fps,
            bitrate_kbps,
            codec: String::new(),
            request_keyframe: false,
        })),
    };
    if client.send(env) {
        1
    } else {
        0
    }
}

/// Switches the video codec without touching fps or bitrate.
///
/// The host restarts its encoder, produces a fresh IDR and reports the codec
/// it actually selected in the next `CaptureState`.
#[no_mangle]
pub extern "C" fn pd_set_codec(client: *mut Client, codec: *const c_char) -> i32 {
    if client.is_null() || codec.is_null() {
        return -1;
    }
    let client = unsafe { &*client };
    let Ok(codec) = unsafe { CStr::from_ptr(codec) }.to_str() else {
        return -1;
    };
    let codec = codec.trim().to_ascii_lowercase();
    if codec != "h264" && codec != "hevc" {
        return -1;
    }
    {
        let shared = client.shared();
        let mut s = crate::lock_shared(&shared);
        s.stats.req_codec = codec.clone();
        if !s.connected {
            return 1;
        }
    }
    let env = Envelope {
        seq: 0,
        body: Some(v1::envelope::Body::CaptureUpdate(v1::CaptureUpdate {
            codec,
            request_keyframe: true,
            ..Default::default()
        })),
    };
    if client.send(env) {
        1
    } else {
        0
    }
}

/// Switches the streamed monitor; keeps the current fps/bitrate.
#[no_mangle]
pub extern "C" fn pd_select_display(client: *mut Client, index: u32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    if client.select_display(index) {
        1
    } else {
        0
    }
}

/// Creates (or removes) a host virtual monitor matching the controller screen.
///
/// `enabled` is a C bool (`0`/`1`). The host streams the monitor as soon as it
/// is attached and removes it when the session ends.
#[no_mangle]
pub extern "C" fn pd_virtual_display(
    client: *mut Client,
    enabled: i32,
    width: u32,
    height: u32,
    refresh_hz: u32,
) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    if client.set_virtual_display(enabled != 0, width, height, refresh_hz) {
        1
    } else {
        0
    }
}

/// Sends local clipboard text to the host.
#[no_mangle]
pub extern "C" fn pd_clipboard_set(client: *mut Client, text: *const c_char) -> i32 {
    if client.is_null() || text.is_null() {
        return -1;
    }
    let client = unsafe { &*client };
    let Ok(text) = unsafe { CStr::from_ptr(text) }.to_str() else {
        return -1;
    };
    if client.set_clipboard(text.to_string()) {
        1
    } else {
        0
    }
}

/// Sends a PNG image to the host clipboard.
#[no_mangle]
pub extern "C" fn pd_clipboard_image_set(client: *mut Client, data: *const u8, len: usize) -> i32 {
    if client.is_null() || (data.is_null() && len > 0) {
        return -1;
    }
    let client = unsafe { &*client };
    let png = if len == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(data, len) }.to_vec()
    };
    if client.set_clipboard_image(png) {
        1
    } else {
        0
    }
}

/// Bytes the newest clipboard image needs, or 0 when there is none.
#[no_mangle]
pub extern "C" fn pd_clipboard_image_len(client: *mut Client) -> i32 {
    if client.is_null() {
        return 0;
    }
    let client = unsafe { &*client };
    let shared = client.shared();
    let guard = crate::lock_shared(&shared);
    guard
        .stats
        .clipboard_image
        .as_ref()
        .map(|png| png.len() as i32)
        .unwrap_or(0)
}

/// Copies the newest clipboard PNG into `buf` and returns its length, or -1.
#[no_mangle]
pub extern "C" fn pd_clipboard_image(client: *mut Client, buf: *mut u8, cap: usize) -> i32 {
    if client.is_null() || buf.is_null() {
        return -1;
    }
    let client = unsafe { &*client };
    let shared = client.shared();
    let guard = crate::lock_shared(&shared);
    let Some(png) = guard.stats.clipboard_image.as_ref() else {
        return 0;
    };
    if png.len() > cap {
        return -(png.len() as i32);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(png.as_ptr(), buf, png.len());
    }
    png.len() as i32
}

/// Sets the host clipboard to already-uploaded host paths (JSON string array).
#[no_mangle]
pub extern "C" fn pd_clipboard_files_set(client: *mut Client, json: *const c_char) -> i32 {
    if client.is_null() || json.is_null() {
        return -1;
    }
    let client = unsafe { &*client };
    let Ok(text) = unsafe { CStr::from_ptr(json) }.to_str() else {
        return -1;
    };
    let Ok(paths) = serde_json::from_str::<Vec<String>>(text) else {
        return -1;
    };
    if client.set_clipboard_files(paths) {
        1
    } else {
        0
    }
}

/// JSON for the files the host clipboard currently holds.
fn clipboard_files_json(files: &[crate::FileEntry]) -> String {
    let items: Vec<String> = files
        .iter()
        .map(|f| {
            format!(
                "{{\"name\":{},\"path\":{},\"dir\":{},\"size\":{},\"mtime\":{}}}",
                json_string(&f.name),
                json_string(&f.path),
                f.is_dir,
                f.size,
                f.mtime
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

/// Bytes the clipboard file list JSON needs, including the terminator.
#[no_mangle]
pub extern "C" fn pd_clipboard_files_len(client: *mut Client) -> i32 {
    if client.is_null() {
        return 0;
    }
    let client = unsafe { &*client };
    let shared = client.shared();
    let guard = crate::lock_shared(&shared);
    clipboard_files_json(&guard.stats.clipboard_files).len() as i32 + 1
}

/// Copies the clipboard file list JSON into `buf` and returns its length.
#[no_mangle]
pub extern "C" fn pd_clipboard_files(client: *mut Client, buf: *mut c_char, cap: usize) -> i32 {
    if client.is_null() || buf.is_null() {
        return -1;
    }
    let client = unsafe { &*client };
    let shared = client.shared();
    let guard = crate::lock_shared(&shared);
    let text = clipboard_files_json(&guard.stats.clipboard_files);
    if text.len() + 1 > cap {
        return -(text.len() as i32 + 1);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), buf as *mut u8, text.len());
        *buf.add(text.len()) = 0;
    }
    text.len() as i32
}

/// Lists a directory on the host (empty path lists the drives).
#[no_mangle]
pub extern "C" fn pd_file_list(client: *mut Client, path: *const c_char) -> i32 {
    if client.is_null() || path.is_null() {
        return -1;
    }
    let client = unsafe { &*client };
    let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else {
        return -1;
    };
    if client.list_files(path.to_string()) {
        1
    } else {
        0
    }
}

/// Pulls `length` bytes at `offset` of a host file.
#[no_mangle]
pub extern "C" fn pd_file_read(
    client: *mut Client,
    path: *const c_char,
    offset: u64,
    length: u32,
) -> i32 {
    if client.is_null() || path.is_null() {
        return -1;
    }
    let client = unsafe { &*client };
    let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else {
        return -1;
    };
    if client.read_file(path.to_string(), offset, length) {
        1
    } else {
        0
    }
}

/// Pushes a slice of a local file to the host.
#[no_mangle]
pub extern "C" fn pd_file_write(
    client: *mut Client,
    path: *const c_char,
    offset: u64,
    data: *const u8,
    len: usize,
    truncate: i32,
) -> i32 {
    if client.is_null() || path.is_null() || (data.is_null() && len > 0) {
        return -1;
    }
    let client = unsafe { &*client };
    let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else {
        return -1;
    };
    let bytes = if len == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(data, len) }.to_vec()
    };
    if client.write_file(path.to_string(), offset, bytes, truncate != 0) {
        1
    } else {
        0
    }
}

/// Copies the payload of the newest downloaded chunk into `out`.
///
/// Returns the number of bytes written, 0 when there is nothing new, or -1 on a
/// bad call (null pointer, or `cap` smaller than the chunk).
#[no_mangle]
pub extern "C" fn pd_file_take(client: *mut Client, out: *mut u8, cap: usize) -> i32 {
    if client.is_null() || out.is_null() {
        return -1;
    }
    let client = unsafe { &*client };
    let guard = client.shared();
    let guard = crate::lock_shared(&guard);
    let Some(chunk) = guard.file_chunk.as_ref() else {
        return 0;
    };
    if chunk.data.is_empty() {
        return 0;
    }
    if chunk.data.len() > cap {
        return -1;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(chunk.data.as_ptr(), out, chunk.data.len());
    }
    chunk.data.len() as i32
}

/// Blanks (or restores) the host's physical screen. `block_input` also blocks
/// keyboard and mouse input at the PC while the screen is blanked.
#[no_mangle]
pub extern "C" fn pd_privacy_screen(client: *mut Client, enabled: i32, block_input: i32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    if client.set_privacy_screen_with_input(enabled != 0, block_input != 0) {
        1
    } else {
        0
    }
}

/// Hides (or shows again) the PC pointer in the streamed picture.
#[no_mangle]
pub extern "C" fn pd_cursor_hidden(client: *mut Client, hidden: i32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    if client.set_cursor_hidden(hidden != 0) {
        1
    } else {
        0
    }
}

/// Turns the host annotation overlay on or off.
#[no_mangle]
pub extern "C" fn pd_set_draw_enabled(client: *mut Client, enabled: i32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    if client.set_draw_enabled(enabled != 0) {
        1
    } else {
        0
    }
}

/// Sends one point of an annotation stroke: phase 1 start, 2 move, 3 end, with
/// coordinates normalized 0..1 of the host monitor.
#[no_mangle]
pub extern "C" fn pd_draw_stroke(client: *mut Client, id: u32, phase: u32, x: f32, y: f32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    if client.draw_stroke(id, phase, x, y) {
        1
    } else {
        0
    }
}

/// Clears every annotation on the host.
#[no_mangle]
pub extern "C" fn pd_clear_draw(client: *mut Client) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    if client.clear_draw() {
        1
    } else {
        0
    }
}

/// Asks the host to arm its power timer. `minutes == 0` cancels it; `action`
/// is 0 shutdown, 1 restart, 2 sleep. The host owns the timer, so it fires
/// even if the controller disconnects.
#[no_mangle]
pub extern "C" fn pd_shutdown_schedule(client: *mut Client, minutes: u32, action: u32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    if client.set_shutdown_schedule(minutes, action) {
        1
    } else {
        0
    }
}

/// Asks the host to perform a system action.
///
/// `kind` uses the protocol enum: 1 lock, 3 reboot, 4 shutdown, 5 sleep,
/// 6 mute, 8 task manager, 9 show desktop, 10 show windows.
#[no_mangle]
pub extern "C" fn pd_system(client: *mut Client, kind: i32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    let env = Envelope {
        seq: 0,
        body: Some(v1::envelope::Body::SystemAction(v1::SystemAction { kind })),
    };
    if client.send(env) {
        1
    } else {
        0
    }
}

/// Opens a remote shell. `shell` is `cmd`, `powershell`, or empty for cmd.
/// The host allows at most five shells per session.
#[no_mangle]
pub extern "C" fn pd_terminal_open(
    client: *mut Client,
    id: u32,
    cols: u32,
    rows: u32,
    shell: *const c_char,
) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    let shell = if shell.is_null() {
        String::new()
    } else {
        match unsafe { CStr::from_ptr(shell) }.to_str() {
            Ok(s) => s.to_string(),
            Err(_) => return -1,
        }
    };
    if client.terminal_open(id, cols, rows, shell) {
        1
    } else {
        0
    }
}

/// Types raw bytes into a shell (UTF-8 text, with `\r` for Enter).
#[no_mangle]
pub extern "C" fn pd_terminal_input(
    client: *mut Client,
    id: u32,
    data: *const u8,
    len: usize,
) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    if data.is_null() && len > 0 {
        return -1;
    }
    let bytes = if len == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(data, len) }.to_vec()
    };
    if client.terminal_input(id, bytes) {
        1
    } else {
        0
    }
}

/// Resizes a shell's pseudoconsole, letting full-screen tools reflow.
#[no_mangle]
pub extern "C" fn pd_terminal_resize(client: *mut Client, id: u32, cols: u32, rows: u32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    if client.terminal_resize(id, cols, rows) {
        1
    } else {
        0
    }
}

/// Closes a shell. The exit code arrives through `pd_terminal_status`.
#[no_mangle]
pub extern "C" fn pd_terminal_close(client: *mut Client, id: u32) -> i32 {
    let Some(client) = (unsafe { client.as_ref() }) else {
        return -1;
    };
    if client.terminal_close(id) {
        1
    } else {
        0
    }
}

/// Drains buffered output for one shell into `out`.
///
/// Returns the number of bytes written (0 when nothing is pending) or -1 on a
/// bad call. Call again while the return value equals `cap`.
#[no_mangle]
pub extern "C" fn pd_terminal_poll(client: *mut Client, id: u32, out: *mut u8, cap: usize) -> i32 {
    if client.is_null() || out.is_null() || cap == 0 {
        return -1;
    }
    let client = unsafe { &*client };
    let shared = client.shared();
    let mut guard = crate::lock_shared(&shared);
    let Some(tab) = guard.terminals.get_mut(&id) else {
        return 0;
    };
    let n = tab.output.len().min(cap);
    if n == 0 {
        return 0;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(tab.output.as_ptr(), out, n);
    }
    tab.output.drain(..n);
    n as i32
}

/// JSON summary of every terminal tab, for the tab bar.
///
/// Writes into `buf` and returns its length, or -1 when the buffer is too
/// small. `pending` is how many output bytes are waiting for the poll call.
#[no_mangle]
pub extern "C" fn pd_terminal_status(client: *mut Client, buf: *mut c_char, cap: usize) -> i32 {
    if client.is_null() || buf.is_null() {
        return -1;
    }
    let client = unsafe { &*client };
    let shared = client.shared();
    let guard = crate::lock_shared(&shared);
    let tabs: Vec<String> = guard
        .terminals
        .iter()
        .map(|(id, tab)| {
            format!(
                "{{\"id\":{},\"open\":{},\"closed\":{},\"exit_code\":{},\"error\":{},\"pending\":{}}}",
                id,
                tab.open,
                tab.closed,
                tab.exit_code,
                json_string(&tab.error),
                tab.output.len()
            )
        })
        .collect();
    let json = format!("{{\"terminals\":[{}]}}", tabs.join(","));
    let bytes = json.as_bytes();
    if bytes.len() + 1 > cap {
        return -1;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, bytes.len());
        *buf.add(bytes.len()) = 0;
    }
    bytes.len() as i32
}
