//! Forwards the controllers plugged into this PC to the host, which replays
//! them on a virtual Xbox pad, like the mobile app does with its own gamepad.

/// Last XInput packet number sent per slot, so an idle pad sends nothing.
/// `None` means the slot is empty (or was never seen).
#[derive(Default)]
pub struct Gamepads {
    last: [Option<u32>; 4],
    /// Asking an empty slot is slow in XInput, so empty slots are re-probed
    /// only every couple of seconds.
    probed: Option<std::time::Instant>,
}

/// One controller reading: (slot, buttons, lt, rt, lx, ly, rx, ry).
pub type Reading = (u32, u32, u32, u32, i32, i32, i32, i32);

impl Gamepads {
    /// Returns the pads whose state changed since the last poll. A pad that
    /// was unplugged reports one neutral reading so nothing stays held.
    #[cfg(windows)]
    pub fn poll(&mut self) -> Vec<Reading> {
        use windows::Win32::UI::Input::XboxController::{XInputGetState, XINPUT_STATE};
        let mut out = Vec::new();
        let probe = self
            .probed
            .is_none_or(|at| at.elapsed() > std::time::Duration::from_secs(2));
        if probe {
            self.probed = Some(std::time::Instant::now());
        }
        for slot in 0..4u32 {
            if !probe && self.last[slot as usize].is_none() {
                continue;
            }
            let mut state = XINPUT_STATE::default();
            // SAFETY: `state` is a valid out pointer for the duration of the call.
            let ok = unsafe { XInputGetState(slot, &mut state) } == 0;
            let index = slot as usize;
            if !ok {
                if self.last[index].take().is_some() {
                    out.push((slot, 0, 0, 0, 0, 0, 0, 0));
                }
                continue;
            }
            if self.last[index] == Some(state.dwPacketNumber) {
                continue;
            }
            self.last[index] = Some(state.dwPacketNumber);
            let g = state.Gamepad;
            out.push((
                slot,
                g.wButtons.0 as u32,
                g.bLeftTrigger as u32,
                g.bRightTrigger as u32,
                g.sThumbLX as i32,
                g.sThumbLY as i32,
                g.sThumbRX as i32,
                g.sThumbRY as i32,
            ));
        }
        out
    }

    #[cfg(not(windows))]
    pub fn poll(&mut self) -> Vec<Reading> {
        Vec::new()
    }
}
