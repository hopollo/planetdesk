//! Shared input conventions between controller and host.

/// Set on a key scancode to mark a real numpad key. The host then injects it
/// without the extended flag, so 0x47-0x53 stay digits instead of the nav
/// block (older clients send bare nav codes and expect extended keys).
pub const SCAN_NUMPAD: u32 = 0x1_0000;
