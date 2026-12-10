import 'dart:convert';
import 'dart:io';
import 'dart:math' as math;
import 'dart:ui' show Offset;

/// XInput button bits understood by the host's virtual gamepad.
abstract final class PadBits {
  static const up = 0x1;
  static const down = 0x2;
  static const left = 0x4;
  static const right = 0x8;
  static const start = 0x10;
  static const back = 0x20;
  static const leftThumb = 0x40;
  static const rightThumb = 0x80;
  static const leftBumper = 0x100;
  static const rightBumper = 0x200;
  static const guide = 0x400;
  static const a = 0x1000;
  static const b = 0x2000;
  static const x = 0x4000;
  static const y = 0x8000;
}

const Map<String, int> kPadButtonBits = {
  'A': PadBits.a,
  'B': PadBits.b,
  'X': PadBits.x,
  'Y': PadBits.y,
  'LB': PadBits.leftBumper,
  'RB': PadBits.rightBumper,
  '↑': PadBits.up,
  '↓': PadBits.down,
  '←': PadBits.left,
  '→': PadBits.right,
  'Start': PadBits.start,
  'Back': PadBits.back,
  'L3': PadBits.leftThumb,
  'R3': PadBits.rightThumb,
  'Guide': PadBits.guide,
};

String padLabelForBit(int bit) {
  for (final entry in kPadButtonBits.entries) {
    if (entry.value == bit) return entry.key;
  }
  return '?';
}

enum VirtualControlKind {
  key,
  mouse,
  joystick,
  padButton,
  padStick,
  padTrigger,
  macro,
  scroll,
}

enum PadStickSide { left, right }

enum PadTriggerSide { left, right }

/// How a wheel control turns a drag into wheel notches.
enum ScrollMode {
  /// Only vertical travel scrolls, like a mouse wheel.
  vertical,

  /// Both axes scroll, like a trackpad.
  directional,

  /// The dominant axis scrolls, so a diagonal drag cannot wobble sideways.
  oneWay,
}

String scrollModeLabel(ScrollMode mode) => switch (mode) {
  ScrollMode.vertical => 'Vertical',
  ScrollMode.directional => 'Directionnel',
  ScrollMode.oneWay => 'Un axe',
};

/// One placed control in a named virtual-control layout.
///
/// Positions and [radius] are normalized. [x]/[y] are the centre of the
/// control in 0..1 of the overlay; [radius] is a fraction of the overlay's
/// shortest side, so a layout keeps its proportions on any screen.
class VirtualControl {
  VirtualControl({
    required this.id,
    required this.kind,
    required this.label,
    required this.x,
    required this.y,
    required this.radius,
    this.keyLabel = '',
    this.mouseButton = 1,
    this.padBit = 0,
    this.stick = PadStickSide.left,
    this.trigger = PadTriggerSide.left,
    this.turbo = false,
    this.toggle = false,
    this.scrollMode = ScrollMode.vertical,
    List<int>? macroDelays,
  }) : macroDelays = macroDelays ?? <int>[];

  final String id;
  final VirtualControlKind kind;

  /// What the button shows on screen.
  String label;

  /// Keyboard label or `W+A+S+D` style pattern, depending on [kind].
  String keyLabel;

  /// Pointer mask: 1 left, 2 right, 4 middle.
  int mouseButton;

  /// XInput button bit for [VirtualControlKind.padButton].
  int padBit;

  /// Which virtual stick this control drives.
  PadStickSide stick;

  /// Which virtual trigger this control drives.
  PadTriggerSide trigger;

  /// Repeats the key or macro while the finger stays down.
  bool turbo;

  /// Taps latch the key down until the control is tapped again.
  bool toggle;

  /// Axis behaviour for [VirtualControlKind.scroll].
  ScrollMode scrollMode;

  /// Gap after each macro step, in milliseconds. Missing entries use the
  /// default gap.
  List<int> macroDelays;

  double x;
  double y;
  double radius;

  Map<String, dynamic> toJson() => {
    'id': id,
    'kind': kind.name,
    'label': label,
    'x': x,
    'y': y,
    'radius': radius,
    'key_label': keyLabel,
    'mouse_button': mouseButton,
    'pad_bit': padBit,
    'stick': stick.name,
    'trigger': trigger.name,
    'turbo': turbo,
    'toggle': toggle,
    'scroll_mode': scrollMode.name,
    'macro_delays': macroDelays,
  };

  static VirtualControl fromJson(Map<String, dynamic> json) {
    final kindName = json['kind'] as String? ?? 'key';
    final kind = VirtualControlKind.values.firstWhere(
      (k) => k.name == kindName,
      orElse: () => VirtualControlKind.key,
    );
    final stickName = json['stick'] as String? ?? 'left';
    final triggerName = json['trigger'] as String? ?? 'left';
    final scrollName = json['scroll_mode'] as String? ?? 'vertical';
    final scrollMode = ScrollMode.values.firstWhere(
      (m) => m.name == scrollName,
      orElse: () => ScrollMode.vertical,
    );
    final delays = (json['macro_delays'] as List?)
        ?.map((value) => (value as num?)?.toInt() ?? 0)
        .toList();
    return VirtualControl(
      id: json['id'] as String? ?? 'control',
      kind: kind,
      label: json['label'] as String? ?? '',
      x: (json['x'] as num?)?.toDouble() ?? 0.5,
      y: (json['y'] as num?)?.toDouble() ?? 0.5,
      radius: (json['radius'] as num?)?.toDouble() ?? 0.06,
      keyLabel: json['key_label'] as String? ?? '',
      mouseButton: (json['mouse_button'] as num?)?.toInt() ?? 1,
      padBit: (json['pad_bit'] as num?)?.toInt() ?? 0,
      stick: stickName == 'right' ? PadStickSide.right : PadStickSide.left,
      trigger: triggerName == 'right'
          ? PadTriggerSide.right
          : PadTriggerSide.left,
      turbo: json['turbo'] as bool? ?? false,
      toggle: json['toggle'] as bool? ?? false,
      scrollMode: scrollMode,
      macroDelays: delays,
    );
  }

  VirtualControl copy() => VirtualControl.fromJson(toJson());
}

class VirtualLayout {
  VirtualLayout({required this.name, List<VirtualControl>? controls})
    : controls = controls ?? <VirtualControl>[];

  String name;
  final List<VirtualControl> controls;

  Map<String, dynamic> toJson() => {
    'name': name,
    'controls': controls.map((c) => c.toJson()).toList(),
  };

  static VirtualLayout fromJson(Map<String, dynamic> json) {
    final raw = json['controls'] as List<dynamic>? ?? const [];
    return VirtualLayout(
      name: json['name'] as String? ?? 'Layout',
      controls: raw
          .cast<Map<String, dynamic>>()
          .map(VirtualControl.fromJson)
          .toList(),
    );
  }

  VirtualLayout copy({String? name}) => VirtualLayout(
    name: name ?? this.name,
    controls: controls.map((c) => c.copy()).toList(),
  );
}

class VirtualLayoutsData {
  VirtualLayoutsData({required this.layouts, required this.activeName});

  final List<VirtualLayout> layouts;
  final String? activeName;

  Map<String, dynamic> toJson() => {
    'active': activeName,
    'layouts': layouts.map((l) => l.toJson()).toList(),
  };

  static VirtualLayoutsData fromJson(Map<String, dynamic> json) {
    final raw = json['layouts'] as List<dynamic>? ?? const [];
    return VirtualLayoutsData(
      layouts: raw
          .cast<Map<String, dynamic>>()
          .map(VirtualLayout.fromJson)
          .toList(),
      activeName: json['active'] as String?,
    );
  }

  String encode() => jsonEncode(toJson());

  static VirtualLayoutsData? decode(String source) {
    try {
      final json = jsonDecode(source);
      if (json is! Map<String, dynamic>) return null;
      return VirtualLayoutsData.fromJson(json);
    } catch (_) {
      return null;
    }
  }

  /// A single layout, wrapped with a format tag and version so a shared file
  /// can be recognised even when it lands outside PlanetDesk.
  static String encodePlan(VirtualLayout layout) =>
      const JsonEncoder.withIndent('  ').convert({
        'format': 'planetdesk-vk-plan',
        'version': 1,
        'layout': layout.toJson(),
      });

  /// Reads a plan file. Accepts a wrapped plan, a bare layout object, or a full
  /// `VirtualLayoutsData` export. Returns every layout found.
  static List<VirtualLayout>? decodePlans(String source) {
    try {
      final json = jsonDecode(source);
      if (json is! Map<String, dynamic>) return null;
      final layout = json['layout'];
      if (layout is Map<String, dynamic>) {
        return [VirtualLayout.fromJson(layout)];
      }
      final layouts = json['layouts'];
      if (layouts is List) {
        return layouts
            .whereType<Map<String, dynamic>>()
            .map(VirtualLayout.fromJson)
            .toList();
      }
      if (json['controls'] is List) {
        return [VirtualLayout.fromJson(json)];
      }
    } catch (_) {
      return null;
    }
    return null;
  }
}

const List<String> kMacroModifierOrder = ['Ctrl', 'Shift', 'Alt', 'Win'];

const Map<String, String> _kMacroAliases = {
  'Control': 'Ctrl',
  'Escape': 'Esc',
  'Return': 'Enter',
  'WinLeft': 'Win',
  'WinRight': 'Win',
  'Meta': 'Win',
};

/// Normalises the labels a macro recorder captures to the names
/// [scancodeForLabel] understands.
String canonicalKeyLabel(String label) {
  final trimmed = label.trim();
  if (trimmed.isEmpty) return trimmed;
  final alias = _kMacroAliases[trimmed];
  if (alias != null) return alias;
  if (trimmed.length == 1) return trimmed.toUpperCase();
  return trimmed;
}

/// Records held-key chords with the gap between them.
///
/// Modifiers are collected while held, so Ctrl then C becomes one `Ctrl+C`
/// step rather than two taps. The clock is injectable so timing is testable.
class MacroRecorder {
  MacroRecorder({DateTime Function()? clock}) : _clock = clock ?? DateTime.now;

  final DateTime Function() _clock;
  final List<List<String>> _steps = <List<String>>[];
  final List<int> _delays = <int>[];
  final Set<String> _held = <String>{};
  final Set<String> _modifiers = <String>{};
  DateTime? _lastStep;

  bool get isEmpty => _steps.isEmpty;
  List<List<String>> get steps => List.unmodifiable(_steps);
  List<int> get delays => List.unmodifiable(_delays);
  String get sequence => _steps.map((step) => step.join('+')).join(', ');

  void key(String label, bool down) {
    final key = canonicalKeyLabel(label);
    if (key.isEmpty) return;
    if (!down) {
      _held.remove(key);
      _modifiers.remove(key);
      return;
    }
    if (kMacroModifierOrder.contains(key)) {
      _modifiers.add(key);
      _held.add(key);
      return;
    }
    // Ignore auto-repeat: a held key is one step until it is released.
    if (!_held.add(key)) return;
    final now = _clock();
    final previous = _lastStep;
    final gap = previous == null
        ? 0
        : now.difference(previous).inMilliseconds.clamp(0, 5000);
    _steps.add([
      for (final modifier in kMacroModifierOrder)
        if (_modifiers.contains(modifier)) modifier,
      key,
    ]);
    _delays.add(gap);
    _lastStep = now;
  }

  void clear() {
    _steps.clear();
    _delays.clear();
    _held.clear();
    _modifiers.clear();
    _lastStep = null;
  }
}

/// Persistence seam so tests can round-trip layouts without touching disk.
abstract class VirtualLayoutsBackend {
  Future<String?> read();
  Future<void> write(String value);
}

/// Stores layouts as JSON in the app's own data directory.
///
/// Deliberately plugin-free like the device store: on Windows a plugin forces
/// Developer Mode symlinks, and one small file does not need that.
class FileVirtualLayoutsBackend implements VirtualLayoutsBackend {
  FileVirtualLayoutsBackend({Directory? directory})
    : _customDirectory = directory;

  final Directory? _customDirectory;

  Directory get _directory {
    final custom = _customDirectory;
    if (custom != null) return custom;
    if (Platform.isAndroid || Platform.isIOS) {
      return Directory('/data/data/com.hopollo.planetdesk/files');
    }
    if (Platform.isWindows) {
      final appData = Platform.environment['APPDATA'];
      if (appData != null && appData.isNotEmpty) {
        return Directory('$appData\\PlanetDesk');
      }
    }
    final home = Platform.environment['HOME'] ?? '.';
    return Directory('$home/.planetdesk');
  }

  File get _file => File(
    '${_directory.path}${Platform.pathSeparator}virtual_control_layouts.json',
  );

  @override
  Future<String?> read() async {
    try {
      final file = _file;
      if (!await file.exists()) return null;
      return await file.readAsString();
    } catch (_) {
      return null;
    }
  }

  @override
  Future<void> write(String value) async {
    try {
      final directory = _directory;
      if (!await directory.exists()) await directory.create(recursive: true);
      await _file.writeAsString(value, flush: true);
    } catch (_) {
      // Storage is best effort; the overlay still works without it.
    }
  }
}

class MemoryVirtualLayoutsBackend implements VirtualLayoutsBackend {
  String? value;

  @override
  Future<String?> read() async => value;

  @override
  Future<void> write(String value) async {
    this.value = value;
  }
}

class VirtualLayoutStore {
  VirtualLayoutStore({VirtualLayoutsBackend? backend})
    : _backend = backend ?? FileVirtualLayoutsBackend();

  final VirtualLayoutsBackend _backend;

  Future<VirtualLayoutsData?> load() async {
    final raw = await _backend.read();
    if (raw == null || raw.isEmpty) return null;
    return VirtualLayoutsData.decode(raw);
  }

  Future<void> save(VirtualLayoutsData data) => _backend.write(data.encode());
}

/// Labels offered by the key picker. Ordered by how often a game needs them.
const List<String> kVirtualKeyLabels = [
  'Space',
  'Enter',
  'Esc',
  'Tab',
  'Shift',
  'Ctrl',
  'Alt',
  'W',
  'A',
  'S',
  'D',
  'Q',
  'E',
  'R',
  'F',
  'G',
  'H',
  'I',
  'J',
  'K',
  'L',
  'M',
  'N',
  'O',
  'P',
  'T',
  'U',
  'V',
  'X',
  'Y',
  'Z',
  'C',
  'B',
  '1',
  '2',
  '3',
  '4',
  '5',
  '6',
  '7',
  '8',
  '9',
  '0',
  'Up',
  'Down',
  'Left',
  'Right',
  'F1',
  'F2',
  'F3',
  'F4',
  'F5',
  'F6',
];

const List<String> kJoystickPatterns = [
  'W+A+S+D',
  'Up+Left+Down+Right',
  'I+J+K+L',
];

/// Chord presets offered by the macro editor. A macro is a comma-separated
/// list of chords, each chord a `+`-joined key combination.
const List<String> kMacroPresets = [
  'Ctrl+C',
  'Ctrl+V',
  'Ctrl+X',
  'Ctrl+Z',
  'Ctrl+S',
  'Alt+Tab',
  'Alt+F4',
  'Ctrl+Shift+Esc',
  'Win+D',
  'Win+E',
  'Ctrl+C, Ctrl+V',
  'Enter, Enter',
];

String joystickDisplayLabel(String pattern) => switch (pattern) {
  'W+A+S+D' => 'WASD',
  'Up+Left+Down+Right' => 'Flèches',
  _ => 'Stick',
};

String macroDisplayLabel(String sequence) {
  final steps = macroSteps(sequence);
  if (steps.isEmpty) return 'Macro';
  if (steps.length == 1) return steps.first.join('+');
  return '${steps.first.join('+')}…';
}

/// Splits a macro into chords, then each chord into its keys.
///
/// `Ctrl+Shift+Esc, Enter` becomes `[[Ctrl, Shift, Esc], [Enter]]`.
List<List<String>> macroSteps(String sequence) {
  return sequence
      .split(RegExp(r'[,;]'))
      .map(
        (step) => step
            .split('+')
            .map((key) => key.trim())
            .where((key) => key.isNotEmpty)
            .toList(),
      )
      .where((step) => step.isNotEmpty)
      .toList();
}

/// Maps a joystick touch offset to the pattern's keys.
///
/// Pattern labels are `+`-joined in up, left, down, right order, matching the
/// common community layouts.
List<String> joystickLabels(String pattern, Offset offset, double radius) {
  final parts = pattern
      .split('+')
      .map((s) => s.trim())
      .where((s) => s.isNotEmpty)
      .toList();
  if (parts.isEmpty || radius <= 0) return const [];
  if (offset.distance < radius * 0.28) return const [];
  final angle = math.atan2(offset.dy, offset.dx); // 0 = right, +y = down
  const step = math.pi / 4;
  final normalized = angle < 0 ? angle + 2 * math.pi : angle;
  final sector = ((normalized + step / 2) / step).floor() % 8;
  final up = sector == 6 || sector == 7 || sector == 5;
  final down = sector == 2 || sector == 1 || sector == 3;
  final left = sector == 4 || sector == 3 || sector == 5;
  final right = sector == 0 || sector == 1 || sector == 7;
  final out = <String>[];
  if (up) out.add(parts[0]);
  if (left && parts.length > 1) out.add(parts[1]);
  if (down && parts.length > 2) out.add(parts[2]);
  if (right && parts.length > 3) out.add(parts[3]);
  return out;
}

VirtualControl keyControl({
  required String id,
  required String keyLabel,
  required double x,
  required double y,
  double radius = 0.06,
}) => VirtualControl(
  id: id,
  kind: VirtualControlKind.key,
  label: keyLabel,
  keyLabel: keyLabel,
  x: x,
  y: y,
  radius: radius,
);

VirtualControl mouseControl({
  required String id,
  required int mask,
  required double x,
  required double y,
  double radius = 0.05,
}) => VirtualControl(
  id: id,
  kind: VirtualControlKind.mouse,
  label: switch (mask) {
    2 => 'RMB',
    4 => 'MMB',
    _ => 'LMB',
  },
  mouseButton: mask,
  x: x,
  y: y,
  radius: radius,
);

VirtualControl joystickControl({
  required String id,
  required double x,
  required double y,
  String pattern = 'W+A+S+D',
  double radius = 0.1,
}) => VirtualControl(
  id: id,
  kind: VirtualControlKind.joystick,
  label: joystickDisplayLabel(pattern),
  keyLabel: pattern,
  x: x,
  y: y,
  radius: radius,
);

VirtualControl padButtonControl({
  required String id,
  required int bit,
  required double x,
  required double y,
  double radius = 0.04,
}) => VirtualControl(
  id: id,
  kind: VirtualControlKind.padButton,
  label: padLabelForBit(bit),
  padBit: bit,
  x: x,
  y: y,
  radius: radius,
);

VirtualControl padStickControl({
  required String id,
  required PadStickSide stick,
  required double x,
  required double y,
  double radius = 0.085,
}) => VirtualControl(
  id: id,
  kind: VirtualControlKind.padStick,
  label: stick == PadStickSide.left ? 'L' : 'R',
  stick: stick,
  x: x,
  y: y,
  radius: radius,
);

VirtualControl padTriggerControl({
  required String id,
  required PadTriggerSide trigger,
  required double x,
  required double y,
  double radius = 0.04,
}) => VirtualControl(
  id: id,
  kind: VirtualControlKind.padTrigger,
  label: trigger == PadTriggerSide.left ? 'LT' : 'RT',
  trigger: trigger,
  x: x,
  y: y,
  radius: radius,
);

VirtualControl macroControl({
  required String id,
  required String sequence,
  required double x,
  required double y,
  double radius = 0.05,
  List<int>? delays,
}) => VirtualControl(
  id: id,
  kind: VirtualControlKind.macro,
  label: macroDisplayLabel(sequence),
  keyLabel: sequence,
  x: x,
  y: y,
  radius: radius,
  macroDelays: delays,
);

VirtualControl scrollControl({
  required String id,
  required double x,
  required double y,
  double radius = 0.055,
  ScrollMode mode = ScrollMode.vertical,
}) => VirtualControl(
  id: id,
  kind: VirtualControlKind.scroll,
  label: mode == ScrollMode.vertical
      ? 'Scroll'
      : 'Scroll ${scrollModeLabel(mode)}',
  x: x,
  y: y,
  radius: radius,
  scrollMode: mode,
);

List<VirtualLayout> defaultVirtualLayouts() => [
  VirtualLayout(
    name: 'Défaut',
    controls: [
      joystickControl(id: 'default-wasd', x: 0.2, y: 0.72, radius: 0.09),
      mouseControl(id: 'default-lmb', mask: 1, x: 0.8, y: 0.62, radius: 0.055),
      mouseControl(id: 'default-rmb', mask: 2, x: 0.9, y: 0.8, radius: 0.055),
      keyControl(id: 'default-space', keyLabel: 'Space', x: 0.5, y: 0.88),
      keyControl(
        id: 'default-shift',
        keyLabel: 'Shift',
        x: 0.34,
        y: 0.88,
        radius: 0.05,
      ),
    ],
  ),
  VirtualLayout(name: 'Manette Xbox', controls: xboxPadControls()),
];

/// Desktop layout: mouse buttons, a wheel ball and the shortcuts a PC desktop
/// needs most.
List<VirtualControl> desktopControls() => [
  joystickControl(id: 'desktop-wasd', x: 0.17, y: 0.7, radius: 0.085),
  mouseControl(id: 'desktop-lmb', mask: 1, x: 0.72, y: 0.62, radius: 0.05),
  mouseControl(id: 'desktop-rmb', mask: 2, x: 0.82, y: 0.78, radius: 0.05),
  scrollControl(id: 'desktop-scroll', x: 0.9, y: 0.56),
  macroControl(
    id: 'desktop-copy',
    sequence: 'Ctrl+C',
    x: 0.52,
    y: 0.9,
    radius: 0.038,
  ),
  macroControl(
    id: 'desktop-paste',
    sequence: 'Ctrl+V',
    x: 0.61,
    y: 0.9,
    radius: 0.038,
  ),
  keyControl(id: 'desktop-enter', keyLabel: 'Enter', x: 0.7, y: 0.9),
  keyControl(
    id: 'desktop-esc',
    keyLabel: 'Esc',
    x: 0.79,
    y: 0.9,
    radius: 0.048,
  ),
  keyControl(
    id: 'desktop-tab',
    keyLabel: 'Tab',
    x: 0.88,
    y: 0.9,
    radius: 0.048,
  ),
];

/// A full virtual Xbox pad laid out like a real Xbox controller: left stick
/// above the D-pad, ABXY above the right stick, bumpers and triggers on the
/// shoulders, View/Guide/Menu in the middle. Everything goes through the
/// XInput gamepad path (ViGEm on the host), not keyboard emulation.
List<VirtualControl> xboxPadControls() => [
  padTriggerControl(
    id: 'pad-lt',
    trigger: PadTriggerSide.left,
    x: 0.08,
    y: 0.22,
    radius: 0.045,
  ),
  padButtonControl(
    id: 'pad-lb',
    bit: PadBits.leftBumper,
    x: 0.18,
    y: 0.24,
    radius: 0.04,
  ),
  padTriggerControl(
    id: 'pad-rt',
    trigger: PadTriggerSide.right,
    x: 0.92,
    y: 0.22,
    radius: 0.045,
  ),
  padButtonControl(
    id: 'pad-rb',
    bit: PadBits.rightBumper,
    x: 0.82,
    y: 0.24,
    radius: 0.04,
  ),
  padStickControl(
    id: 'pad-lstick',
    stick: PadStickSide.left,
    x: 0.13,
    y: 0.5,
    radius: 0.09,
  ),
  padButtonControl(
    id: 'pad-up',
    bit: PadBits.up,
    x: 0.3,
    y: 0.66,
    radius: 0.034,
  ),
  padButtonControl(
    id: 'pad-left',
    bit: PadBits.left,
    x: 0.255,
    y: 0.75,
    radius: 0.034,
  ),
  padButtonControl(
    id: 'pad-right',
    bit: PadBits.right,
    x: 0.345,
    y: 0.75,
    radius: 0.034,
  ),
  padButtonControl(
    id: 'pad-down',
    bit: PadBits.down,
    x: 0.3,
    y: 0.84,
    radius: 0.034,
  ),
  padButtonControl(
    id: 'pad-back',
    bit: PadBits.back,
    x: 0.42,
    y: 0.5,
    radius: 0.03,
  ),
  padButtonControl(
    id: 'pad-guide',
    bit: PadBits.guide,
    x: 0.5,
    y: 0.42,
    radius: 0.034,
  ),
  padButtonControl(
    id: 'pad-start',
    bit: PadBits.start,
    x: 0.58,
    y: 0.5,
    radius: 0.03,
  ),
  padButtonControl(
    id: 'pad-y',
    bit: PadBits.y,
    x: 0.87,
    y: 0.38,
    radius: 0.042,
  ),
  padButtonControl(
    id: 'pad-x',
    bit: PadBits.x,
    x: 0.81,
    y: 0.48,
    radius: 0.042,
  ),
  padButtonControl(
    id: 'pad-b',
    bit: PadBits.b,
    x: 0.93,
    y: 0.48,
    radius: 0.042,
  ),
  padButtonControl(
    id: 'pad-a',
    bit: PadBits.a,
    x: 0.87,
    y: 0.58,
    radius: 0.042,
  ),
  padStickControl(
    id: 'pad-rstick',
    stick: PadStickSide.right,
    x: 0.7,
    y: 0.75,
    radius: 0.09,
  ),
];
