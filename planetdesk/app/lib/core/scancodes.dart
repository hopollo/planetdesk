/// Windows / PC keyboard scancodes (set 1), the values the host injects with
/// `keybd_event`.
library;

/// Label -> PC scancode, covering the on-screen keyboard, virtual key plans and
/// the Windows shortcut sheet.
const Map<String, int> kScancodes = {
  'Esc': 0x01,
  'Escape': 0x01,
  '1': 0x02,
  '2': 0x03,
  '3': 0x04,
  '4': 0x05,
  '5': 0x06,
  '6': 0x07,
  '7': 0x08,
  '8': 0x09,
  '9': 0x0A,
  '0': 0x0B,
  '-': 0x0C,
  '=': 0x0D,
  'Backspace': 0x0E,
  'Tab': 0x0F,
  'Q': 0x10,
  'W': 0x11,
  'E': 0x12,
  'R': 0x13,
  'T': 0x14,
  'Y': 0x15,
  'U': 0x16,
  'I': 0x17,
  'O': 0x18,
  'P': 0x19,
  '[': 0x1A,
  ']': 0x1B,
  'Enter': 0x1C,
  'Ctrl': 0x1D,
  'Control': 0x1D,
  'A': 0x1E,
  'S': 0x1F,
  'D': 0x20,
  'F': 0x21,
  'G': 0x22,
  'H': 0x23,
  'J': 0x24,
  'K': 0x25,
  'L': 0x26,
  ';': 0x27,
  "'": 0x28,
  '`': 0x29,
  'Shift': 0x2A,
  '\\': 0x2B,
  'Z': 0x2C,
  'X': 0x2D,
  'C': 0x2E,
  'V': 0x2F,
  'B': 0x30,
  'N': 0x31,
  'M': 0x32,
  ',': 0x33,
  '.': 0x34,
  '/': 0x35,
  'Alt': 0x38,
  'Space': 0x39,
  'CapsLock': 0x3A,
  'F1': 0x3B,
  'F2': 0x3C,
  'F3': 0x3D,
  'F4': 0x3E,
  'F5': 0x3F,
  'F6': 0x40,
  'F7': 0x41,
  'F8': 0x42,
  'F9': 0x43,
  'F10': 0x44,
  'NumLock': 0x45,
  'ScrollLock': 0x46,
  'F11': 0x57,
  'F12': 0x58,
  'Up': 0x48,
  'Left': 0x4B,
  'Right': 0x4D,
  'Down': 0x50,
  'Insert': 0x52,
  'Delete': 0x53,
  'Home': 0x47,
  'End': 0x4F,
  'PageUp': 0x49,
  'PageDown': 0x51,
  'Win': 0x5B,
  'Menu': 0x5D,
};

/// Extended (E0-prefixed) keys need the 0xE0 prefix on the host. We keep the
/// table simple and let the host treat these as extended.
const Set<int> kExtendedScancodes = {0x47, 0x48, 0x49, 0x4B, 0x4D, 0x4F, 0x50, 0x51, 0x52, 0x53, 0x5B, 0x5D};

/// Resolves a key label to a scancode, tolerating case and a few aliases.
int? scancodeForLabel(String label) {
  final direct = kScancodes[label];
  if (direct != null) return direct;
  final upper = label.toUpperCase();
  if (upper.length == 1) {
    final byUpper = kScancodes[upper];
    if (byUpper != null) return byUpper;
  }
  final titled = label.length == 1 ? label.toUpperCase() : label;
  return kScancodes[titled] ?? kScancodes[label.toLowerCase()];
}

/// Reverse lookup, using the canonical label for each key.
String? labelForScancode(int scancode) {
  const aliases = {'Escape', 'Control'};
  for (final entry in kScancodes.entries) {
    if (entry.value == scancode && !aliases.contains(entry.key)) {
      return entry.key;
    }
  }
  return null;
}

/// USB HID keyboard usage id -> PC scancode, for physical keyboards attached to
/// the phone/tablet. Covers the alphanumeric block and common control keys.
int? scancodeForHid(int usage) {
  if (usage >= 0x04 && usage <= 0x1D) {
    // a..z
    const letters = [
      0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26,
      0x32, 0x31, 0x18, 0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D,
      0x15, 0x2C,
    ];
    return letters[usage - 0x04];
  }
  if (usage >= 0x1E && usage <= 0x26) {
    // 1..9
    return 0x02 + (usage - 0x1E);
  }
  const map = <int, int>{
    0x27: 0x0B, // 0
    0x28: 0x1C, // enter
    0x29: 0x01, // escape
    0x2A: 0x0E, // backspace
    0x2B: 0x0F, // tab
    0x2C: 0x39, // space
    0x2D: 0x0C, // -
    0x2E: 0x0D, // =
    0x2F: 0x1A, // [
    0x30: 0x1B, // ]
    0x31: 0x2B, // backslash
    0x33: 0x27, // ;
    0x34: 0x28, // '
    0x35: 0x29, // `
    0x36: 0x33, // ,
    0x37: 0x34, // .
    0x38: 0x35, // /
    0x39: 0x3A, // caps lock
    0x3A: 0x3B, // f1
    0x3B: 0x3C,
    0x3C: 0x3D,
    0x3D: 0x3E,
    0x3E: 0x3F,
    0x3F: 0x40,
    0x40: 0x41,
    0x41: 0x42,
    0x42: 0x43,
    0x43: 0x44,
    0x44: 0x57,
    0x45: 0x58,
    0x49: 0x52, // insert
    0x4A: 0x47, // home
    0x4B: 0x49, // page up
    0x4C: 0x53, // delete
    0x4D: 0x4F, // end
    0x4E: 0x51, // page down
    0x4F: 0x4D, // right
    0x50: 0x4B, // left
    0x51: 0x50, // down
    0x52: 0x48, // up
    0xE0: 0x1D, // left ctrl
    0xE1: 0x2A, // left shift
    0xE2: 0x38, // left alt
    0xE3: 0x5B, // left gui
    0xE4: 0x1D, // right ctrl
    0xE5: 0x36, // right shift
    0xE6: 0x38, // right alt
    0xE7: 0x5D, // right gui
  };
  return map[usage];
}

/// PC scancodes the desktop keyboard path needs on top of [scancodeForHid].
///
/// Extended keys carry the 0xE0 prefix the host understands (`0xE01D` is right
/// Ctrl, as opposed to left Ctrl at `0x1D`). The keypad digits are left out on
/// purpose: set 1 gives them the same codes as the arrow/navigation block, so
/// the host cannot tell `Numpad 1` from `End` without an extended flag.
const Map<int, int> _desktopHidScancodes = {
  0xE4: 0xE01D, // right ctrl
  0xE6: 0xE038, // right alt / alt gr
  0xE7: 0xE05C, // right gui
  0x53: 0x45, // num lock
  0x54: 0xE035, // keypad /
  0x55: 0x37, // keypad *
  0x56: 0x4A, // keypad -
  0x57: 0x4E, // keypad +
  0x58: 0xE01C, // keypad enter
  0x64: 0x56, // non-US backslash
  0x65: 0xE05D, // menu
};

/// Scancode for a physical key on a desktop keyboard.
///
/// [scancodeForHid] covers the shared alphanumeric block; this adds the
/// right-hand modifiers and keypad operators a PC keyboard has and a phone
/// does not. Returns null for keys the host has no injection path for.
int? desktopScancodeForHid(int usage) {
  final special = _desktopHidScancodes[usage];
  if (special != null) return special;
  return scancodeForHid(usage);
}
