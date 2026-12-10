//! Map egui events to the protocol's input messages.
//!
//! All of this is pure arithmetic, so the letterboxing and the scancode table
//! can be tested without a window or a host.

use eframe::egui;
use egui::{Key, Pos2, Rect, Vec2};

/// PC set-1 scancode for a logical key, matching the host's `keybd_event`
/// injection. Extended keys keep the 0xE0 prefix the host expects.
pub fn scancode(key: Key) -> Option<u32> {
    Some(match key {
        Key::Escape => 0x01,
        Key::Num1 => 0x02,
        Key::Num2 => 0x03,
        Key::Num3 => 0x04,
        Key::Num4 => 0x05,
        Key::Num5 => 0x06,
        Key::Num6 => 0x07,
        Key::Num7 => 0x08,
        Key::Num8 => 0x09,
        Key::Num9 => 0x0A,
        Key::Num0 => 0x0B,
        Key::Minus => 0x0C,
        Key::Equals | Key::Plus => 0x0D,
        Key::Backspace => 0x0E,
        Key::Tab => 0x0F,
        Key::Q => 0x10,
        Key::W => 0x11,
        Key::E => 0x12,
        Key::R => 0x13,
        Key::T => 0x14,
        Key::Y => 0x15,
        Key::U => 0x16,
        Key::I => 0x17,
        Key::O => 0x18,
        Key::P => 0x19,
        Key::OpenBracket | Key::OpenCurlyBracket => 0x1A,
        Key::CloseBracket | Key::CloseCurlyBracket => 0x1B,
        Key::Enter => 0x1C,
        Key::A => 0x1E,
        Key::S => 0x1F,
        Key::D => 0x20,
        Key::F => 0x21,
        Key::G => 0x22,
        Key::H => 0x23,
        Key::J => 0x24,
        Key::K => 0x25,
        Key::L => 0x26,
        Key::Semicolon | Key::Colon => 0x27,
        Key::Quote => 0x28,
        Key::Backtick => 0x29,
        Key::Backslash | Key::Pipe => 0x2B,
        Key::Z => 0x2C,
        Key::X => 0x2D,
        Key::C => 0x2E,
        Key::V => 0x2F,
        Key::B => 0x30,
        Key::N => 0x31,
        Key::M => 0x32,
        Key::Comma => 0x33,
        Key::Period => 0x34,
        Key::Slash | Key::Questionmark => 0x35,
        Key::Space => 0x39,
        Key::F1 => 0x3B,
        Key::F2 => 0x3C,
        Key::F3 => 0x3D,
        Key::F4 => 0x3E,
        Key::F5 => 0x3F,
        Key::F6 => 0x40,
        Key::F7 => 0x41,
        Key::F8 => 0x42,
        Key::F9 => 0x43,
        Key::F10 => 0x44,
        Key::F11 => 0x57,
        Key::F12 => 0x58,
        Key::Home => 0x47,
        Key::ArrowUp => 0x48,
        Key::PageUp => 0x49,
        Key::ArrowLeft => 0x4B,
        Key::ArrowRight => 0x4D,
        Key::End => 0x4F,
        Key::ArrowDown => 0x50,
        Key::PageDown => 0x51,
        Key::Insert => 0x52,
        Key::Delete => 0x53,
        _ => return None,
    })
}

/// Scancodes for the three modifiers Windows delivers normally. Left Alt is
/// captured by the hotkey hook and forwarded from there instead.
pub fn modifier_states(modifiers: egui::Modifiers) -> [(u32, bool); 3] {
    [
        (0x2A, modifiers.shift),
        (0x1D, modifiers.ctrl),
        (0x38, modifiers.alt),
    ]
}

/// Largest rect with the video's aspect ratio that fits inside `area`.
pub fn fit(area: Rect, video: Vec2) -> Rect {
    if video.x <= 0.0 || video.y <= 0.0 || area.width() <= 0.0 || area.height() <= 0.0 {
        return area;
    }
    let scale = (area.width() / video.x).min(area.height() / video.y);
    let size = video * scale;
    Rect::from_center_size(area.center(), size)
}

/// Normalized picture coordinates, clamped so a drag that leaves the picture
/// keeps pressing the nearest edge instead of sending values the host rejects.
pub fn normalize(pos: Pos2, picture: Rect) -> Option<(f32, f32)> {
    if picture.width() <= 0.0 || picture.height() <= 0.0 {
        return None;
    }
    let x = ((pos.x - picture.left()) / picture.width()).clamp(0.0, 1.0);
    let y = ((pos.y - picture.top()) / picture.height()).clamp(0.0, 1.0);
    Some((x, y))
}

/// Protocol pointer bitmask: 1 left, 2 right, 4 middle.
pub fn button_mask(primary: bool, secondary: bool, middle: bool) -> u32 {
    u32::from(primary) | (u32::from(secondary) << 1) | (u32::from(middle) << 2)
}

/// One wheel notch is 120 units. egui reports positive deltas for scrolling up,
/// which is also the sign the host expects.
pub fn wheel(delta_y: f32) -> i32 {
    if delta_y > 0.0 {
        120
    } else if delta_y < 0.0 {
        -120
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, h))
    }

    #[test]
    fn scancodes_cover_the_letters_and_navigation_block() {
        assert_eq!(scancode(Key::A), Some(0x1E));
        assert_eq!(scancode(Key::Z), Some(0x2C));
        assert_eq!(scancode(Key::Num0), Some(0x0B));
        assert_eq!(scancode(Key::Enter), Some(0x1C));
        assert_eq!(scancode(Key::ArrowUp), Some(0x48));
        assert_eq!(scancode(Key::F12), Some(0x58));
        assert_eq!(scancode(Key::BrowserBack), None);
        assert_eq!(scancode(Key::Copy), None);
    }

    #[test]
    fn wide_picture_is_letterboxed_top_and_bottom() {
        let fitted = fit(rect(0.0, 0.0, 800.0, 800.0), Vec2::new(1600.0, 900.0));
        assert_eq!(fitted.width(), 800.0);
        assert!((fitted.height() - 450.0).abs() < 0.01);
        assert!((fitted.top() - 175.0).abs() < 0.01);
    }

    #[test]
    fn tall_picture_is_pillarboxed_left_and_right() {
        let fitted = fit(rect(0.0, 0.0, 800.0, 800.0), Vec2::new(900.0, 1600.0));
        assert_eq!(fitted.height(), 800.0);
        assert!((fitted.width() - 450.0).abs() < 0.01);
        assert!((fitted.left() - 175.0).abs() < 0.01);
    }

    #[test]
    fn pointer_is_normalized_and_clamped_to_the_picture() {
        let picture = rect(100.0, 50.0, 400.0, 200.0);
        assert_eq!(normalize(Pos2::new(100.0, 50.0), picture), Some((0.0, 0.0)));
        assert_eq!(
            normalize(Pos2::new(500.0, 250.0), picture),
            Some((1.0, 1.0))
        );
        assert_eq!(
            normalize(Pos2::new(300.0, 150.0), picture),
            Some((0.5, 0.5))
        );
        assert_eq!(normalize(Pos2::new(0.0, 0.0), picture), Some((0.0, 0.0)));
    }

    #[test]
    fn buttons_and_wheel_match_the_protocol() {
        assert_eq!(button_mask(false, false, false), 0);
        assert_eq!(button_mask(true, false, false), 1);
        assert_eq!(button_mask(false, true, false), 2);
        assert_eq!(button_mask(false, false, true), 4);
        assert_eq!(button_mask(true, true, true), 7);
        assert_eq!(wheel(20.0), 120);
        assert_eq!(wheel(-20.0), -120);
        assert_eq!(wheel(0.0), 0);
    }
}
