import 'dart:async';
import 'dart:io';
import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../../core/host_files.dart';
import '../../core/scancodes.dart';
import '../../core/theme.dart';
import 'virtual_controls_model.dart';

/// Slot used by the virtual pad. Physical controllers start at 0, so a
/// physical pad and the on-screen pad can coexist.
const int _virtualPadIndex = 1;

/// Resting opacity of the on-screen pad glyphs: visible over the game picture
/// without hiding it. Pressed controls brighten so a touch is obvious.
const double kPadControlIdleOpacity = 0.35;
const double kPadControlPressedOpacity = 0.7;

/// Editable on-screen game controls drawn over the remote picture.
///
/// Play mode sends keyboard, mouse and gamepad input. Editor mode lets the
/// user add, move, resize and delete controls, then saves named layouts.
class VirtualControlsLayer extends StatefulWidget {
  const VirtualControlsLayer({
    super.key,
    required this.onKey,
    required this.onMouseButton,
    required this.onPad,
    this.onScroll,
    this.store,
    this.railWidth = 100,
    this.railHeight = 88,
    this.topChromeHeight = 56,
  });

  final void Function(int scancode, bool down) onKey;
  final void Function(int mask, bool down) onMouseButton;
  final void Function(
    int index,
    int buttons,
    int leftTrigger,
    int rightTrigger,
    int thumbLx,
    int thumbLy,
    int thumbRx,
    int thumbRy,
  )
  onPad;

  /// One wheel notch on each axis: positive scrolls down and right.
  final void Function(int dx, int dy)? onScroll;

  /// Injected by tests; production uses a JSON file in the app data dir.
  final VirtualLayoutStore? store;

  /// Width reserved for the session rail on the right in landscape. Mirrors
  /// `SessionPage`: an 84 dp rail plus its 8 dp padding on each side. Controls
  /// are kept left of this so they never hide under the rail.
  final double railWidth;

  /// Height reserved for the session rail under the picture in portrait. The
  /// rail buttons plus their outer padding.
  final double railHeight;

  /// Height of the status strip above the picture in portrait.
  final double topChromeHeight;

  @override
  State<VirtualControlsLayer> createState() => _VirtualControlsLayerState();
}

class _VirtualControlsLayerState extends State<VirtualControlsLayer> {
  late final VirtualLayoutStore _store;
  late final VirtualPadOutput _pad;

  List<VirtualLayout> _layouts = <VirtualLayout>[];
  String? _active;
  bool _loaded = false;
  bool _editing = false;
  String? _selectedId;

  /// Scancode -> number of controls holding it. Two controls may press the
  /// same key (a joystick and a button), so only the last release sends up.
  final Map<int, int> _heldKeys = <int, int>{};
  final Map<String, Set<int>> _joystickHeld = <String, Set<int>>{};
  int _mouseMask = 0;
  int _idCounter = 0;
  Timer? _saveTimer;
  double _surfaceMin = 1;

  /// Invalidates a macro that is still playing when the layer goes away or
  /// the user changes layout.
  int _macroGeneration = 0;

  /// Macro recording captures the next key taps instead of sending them.
  bool _recording = false;
  String? _recordTargetId;
  MacroRecorder _recorder = MacroRecorder();

  static const MethodChannel _shareChannel = MethodChannel('planetdesk/files');

  @override
  void initState() {
    super.initState();
    _store = widget.store ?? VirtualLayoutStore();
    _pad = VirtualPadOutput(widget.onPad);
    _load();
  }

  @override
  void dispose() {
    _stopRecording(save: false, notify: false);
    _releaseAll();
    if (_loaded) unawaited(_saveNow());
    _saveTimer?.cancel();
    super.dispose();
  }

  Future<void> _load() async {
    final data = await _store.load();
    if (!mounted) return;
    final layouts = (data != null && data.layouts.isNotEmpty)
        ? data.layouts
        : defaultVirtualLayouts();
    // Upgrade the pre-Xbox-shaped pad (no triggers/Guide) to the real layout.
    for (var i = 0; i < layouts.length; i++) {
      final l = layouts[i];
      if (l.name == 'Manette Xbox' &&
          !l.controls.any((c) => c.id == 'pad-lt')) {
        layouts[i] = VirtualLayout(name: l.name, controls: xboxPadControls());
      }
    }
    // A fresh install starts on the Xbox pad. Once the user picks a layout
    // that choice is saved in activeName and must win: forcing the pad on
    // every start would silently ignore the picker.
    const builtIn = {'Défaut', 'Manette Xbox'};
    final onlyBuiltIn = layouts.every((l) => builtIn.contains(l.name));
    var active = data?.activeName;
    if (active == null || !layouts.any((l) => l.name == active)) {
      active = onlyBuiltIn && layouts.any((l) => l.name == 'Manette Xbox')
          ? 'Manette Xbox'
          : layouts.first.name;
    }
    setState(() {
      _layouts = layouts;
      _active = active;
      _loaded = true;
    });
  }

  VirtualLayout get _layout {
    for (final layout in _layouts) {
      if (layout.name == _active) return layout;
    }
    return _layouts.first;
  }

  VirtualControl? get _selected {
    final id = _selectedId;
    if (id == null) return null;
    for (final control in _layout.controls) {
      if (control.id == id) return control;
    }
    return null;
  }

  String _newId(String prefix) =>
      '$prefix-${DateTime.now().microsecondsSinceEpoch}-${_idCounter++}';

  void _mutate(VoidCallback change) {
    setState(change);
    _scheduleSave();
  }

  void _scheduleSave() {
    _saveTimer?.cancel();
    _saveTimer = Timer(const Duration(milliseconds: 350), _saveNow);
  }

  Future<void> _saveNow() async {
    _saveTimer?.cancel();
    _saveTimer = null;
    await _store.save(
      VirtualLayoutsData(layouts: _layouts, activeName: _active),
    );
  }

  // ---- input sending ------------------------------------------------------

  void _key(int scancode, bool down) {
    if (_recording) {
      final label = labelForScancode(scancode);
      if (label != null) _recordKey(label, down);
      return;
    }
    if (down) {
      final count = _heldKeys[scancode] ?? 0;
      _heldKeys[scancode] = count + 1;
      if (count > 0) return;
    } else {
      final count = _heldKeys[scancode] ?? 0;
      if (count == 0) return;
      if (count > 1) {
        _heldKeys[scancode] = count - 1;
        return;
      }
      _heldKeys.remove(scancode);
    }
    widget.onKey(scancode, down);
  }

  void _mouseButton(int mask, bool down) {
    if (down) {
      if (_mouseMask & mask != 0) return;
      _mouseMask |= mask;
    } else {
      if (_mouseMask & mask == 0) return;
      _mouseMask &= ~mask;
    }
    widget.onMouseButton(mask, down);
  }

  void _joystick(VirtualControl control, List<String> labels) {
    final wanted = <int>{};
    for (final label in labels) {
      final scancode = scancodeForLabel(label);
      if (scancode != null) wanted.add(scancode);
    }
    final held = _joystickHeld.putIfAbsent(control.id, () => <int>{});
    for (final scancode in held.difference(wanted)) {
      _key(scancode, false);
    }
    for (final scancode in wanted.difference(held)) {
      _key(scancode, true);
    }
    _joystickHeld[control.id] = wanted;
  }

  void _releaseAll() {
    _macroGeneration += 1;
    for (final scancode in _heldKeys.keys.toList()) {
      widget.onKey(scancode, false);
    }
    _heldKeys.clear();
    _joystickHeld.clear();
    final mask = _mouseMask;
    _mouseMask = 0;
    if (mask != 0) widget.onMouseButton(mask, false);
    _pad.reset();
  }

  /// Plays a chord list in order. Each step presses its keys top to bottom and
  /// releases them bottom to top, with a short gap so games see distinct taps.
  Future<void> _playMacro(VirtualControl control) async {
    final steps = macroSteps(control.keyLabel);
    if (steps.isEmpty) return;
    if (_recording) return;
    final generation = ++_macroGeneration;
    for (var index = 0; index < steps.length; index += 1) {
      final step = steps[index];
      if (!mounted || generation != _macroGeneration) return;
      final pressed = <int>[];
      for (final label in step) {
        final scancode = scancodeForLabel(label);
        if (scancode == null) continue;
        pressed.add(scancode);
        _key(scancode, true);
        await Future<void>.delayed(const Duration(milliseconds: 16));
      }
      await Future<void>.delayed(const Duration(milliseconds: 24));
      for (final scancode in pressed.reversed) {
        if (!mounted || generation != _macroGeneration) return;
        _key(scancode, false);
      }
      final delay = index < control.macroDelays.length
          ? control.macroDelays[index].clamp(0, 5000)
          : 45;
      await Future<void>.delayed(Duration(milliseconds: delay));
    }
  }

  // ---- macro recording ----------------------------------------------------

  void _startRecording(VirtualControl control) {
    _releaseAll();
    _recorder = MacroRecorder();
    _recordTargetId = control.id;
    _recording = true;
    _editing = false;
    _selectedId = null;
    HardwareKeyboard.instance.addHandler(_onHardwareKey);
    setState(() {});
  }

  void _stopRecording({bool save = true, bool notify = true}) {
    if (!_recording) return;
    HardwareKeyboard.instance.removeHandler(_onHardwareKey);
    final target = _findControl(_recordTargetId);
    final sequence = _recorder.sequence;
    final delays = _recorder.delays;
    _recording = false;
    _recordTargetId = null;
    if (save && target != null && sequence.isNotEmpty) {
      _mutate(() {
        target.keyLabel = sequence;
        target.macroDelays = List<int>.of(delays);
        target.label = macroDisplayLabel(sequence);
      });
    } else if (notify && mounted) {
      setState(() {});
    }
  }

  VirtualControl? _findControl(String? id) {
    if (id == null) return null;
    for (final layout in _layouts) {
      for (final control in layout.controls) {
        if (control.id == id) return control;
      }
    }
    return null;
  }

  void _recordKey(String label, bool down) {
    _recorder.key(label, down);
    setState(() {});
  }

  bool _onHardwareKey(KeyEvent event) {
    if (!_recording) return false;
    final scancode = scancodeForHid(event.physicalKey.usbHidUsage);
    final label = scancode == null ? null : labelForScancode(scancode);
    if (label == null) return false;
    if (event is KeyDownEvent) {
      _recordKey(label, true);
    } else if (event is KeyUpEvent) {
      _recordKey(label, false);
    }
    return false;
  }

  // ---- editing ------------------------------------------------------------

  void _toggleEditing() {
    if (_editing) {
      _releaseAll();
      _saveNow();
    }
    setState(() {
      _editing = !_editing;
      _selectedId = null;
    });
  }

  void _selectLayout(String name) {
    if (name == _active) return;
    _releaseAll();
    setState(() {
      _active = name;
      _selectedId = null;
    });
    _scheduleSave();
  }

  Offset _freeSpot() {
    final n = _layout.controls.length;
    return Offset(
      (0.5 + ((n % 4) - 1.5) * 0.08).clamp(0.08, 0.92).toDouble(),
      (0.5 + ((n ~/ 4) % 3 - 1) * 0.12).clamp(0.12, 0.88).toDouble(),
    );
  }

  void _addControls(List<VirtualControl> controls) {
    if (controls.isEmpty) return;
    _mutate(() {
      _layout.controls.addAll(controls);
      _selectedId = controls.last.id;
    });
  }

  void _addKey({String label = 'Enter'}) {
    final spot = _freeSpot();
    _addControls([
      keyControl(id: _newId('key'), keyLabel: label, x: spot.dx, y: spot.dy),
    ]);
  }

  void _addDpad() {
    final spot = _freeSpot();
    const gap = 0.05;
    const radius = 0.032;
    _addControls([
      padButtonControl(
        id: _newId('pad-up'),
        bit: PadBits.up,
        x: spot.dx,
        y: (spot.dy - gap).clamp(0.05, 0.95),
        radius: radius,
      ),
      padButtonControl(
        id: _newId('pad-left'),
        bit: PadBits.left,
        x: (spot.dx - gap).clamp(0.05, 0.95),
        y: spot.dy,
        radius: radius,
      ),
      padButtonControl(
        id: _newId('pad-right'),
        bit: PadBits.right,
        x: (spot.dx + gap).clamp(0.05, 0.95),
        y: spot.dy,
        radius: radius,
      ),
      padButtonControl(
        id: _newId('pad-down'),
        bit: PadBits.down,
        x: spot.dx,
        y: (spot.dy + gap).clamp(0.05, 0.95),
        radius: radius,
      ),
    ]);
  }

  void _addFromMenu(_AddKind kind) {
    final spot = _freeSpot();
    switch (kind) {
      case _AddKind.key:
        _addKey();
      case _AddKind.mouseLeft:
        _addControls([
          mouseControl(id: _newId('mouse'), mask: 1, x: spot.dx, y: spot.dy),
        ]);
      case _AddKind.mouseRight:
        _addControls([
          mouseControl(id: _newId('mouse'), mask: 2, x: spot.dx, y: spot.dy),
        ]);
      case _AddKind.mouseMiddle:
        _addControls([
          mouseControl(id: _newId('mouse'), mask: 4, x: spot.dx, y: spot.dy),
        ]);
      case _AddKind.joystickWasd:
        _addControls([
          joystickControl(id: _newId('stick'), x: spot.dx, y: spot.dy),
        ]);
      case _AddKind.joystickArrows:
        _addControls([
          joystickControl(
            id: _newId('stick'),
            x: spot.dx,
            y: spot.dy,
            pattern: 'Up+Left+Down+Right',
          ),
        ]);
      case _AddKind.padA:
        _addControls([
          padButtonControl(
            id: _newId('pad-a'),
            bit: PadBits.a,
            x: spot.dx,
            y: spot.dy,
          ),
        ]);
      case _AddKind.padB:
        _addControls([
          padButtonControl(
            id: _newId('pad-b'),
            bit: PadBits.b,
            x: spot.dx,
            y: spot.dy,
          ),
        ]);
      case _AddKind.padX:
        _addControls([
          padButtonControl(
            id: _newId('pad-x'),
            bit: PadBits.x,
            x: spot.dx,
            y: spot.dy,
          ),
        ]);
      case _AddKind.padY:
        _addControls([
          padButtonControl(
            id: _newId('pad-y'),
            bit: PadBits.y,
            x: spot.dx,
            y: spot.dy,
          ),
        ]);
      case _AddKind.padLeftBumper:
        _addControls([
          padButtonControl(
            id: _newId('pad-lb'),
            bit: PadBits.leftBumper,
            x: spot.dx,
            y: spot.dy,
          ),
        ]);
      case _AddKind.padRightBumper:
        _addControls([
          padButtonControl(
            id: _newId('pad-rb'),
            bit: PadBits.rightBumper,
            x: spot.dx,
            y: spot.dy,
          ),
        ]);
      case _AddKind.padStart:
        _addControls([
          padButtonControl(
            id: _newId('pad-start'),
            bit: PadBits.start,
            x: spot.dx,
            y: spot.dy,
          ),
        ]);
      case _AddKind.padBack:
        _addControls([
          padButtonControl(
            id: _newId('pad-back'),
            bit: PadBits.back,
            x: spot.dx,
            y: spot.dy,
          ),
        ]);
      case _AddKind.padStickLeft:
        _addControls([
          padStickControl(
            id: _newId('pad-lstick'),
            stick: PadStickSide.left,
            x: spot.dx,
            y: spot.dy,
          ),
        ]);
      case _AddKind.padStickRight:
        _addControls([
          padStickControl(
            id: _newId('pad-rstick'),
            stick: PadStickSide.right,
            x: spot.dx,
            y: spot.dy,
          ),
        ]);
      case _AddKind.padTriggerLeft:
        _addControls([
          padTriggerControl(
            id: _newId('pad-lt'),
            trigger: PadTriggerSide.left,
            x: spot.dx,
            y: spot.dy,
          ),
        ]);
      case _AddKind.padTriggerRight:
        _addControls([
          padTriggerControl(
            id: _newId('pad-rt'),
            trigger: PadTriggerSide.right,
            x: spot.dx,
            y: spot.dy,
          ),
        ]);
      case _AddKind.macro:
        _addControls([
          macroControl(
            id: _newId('macro'),
            sequence: 'Ctrl+C',
            x: spot.dx,
            y: spot.dy,
          ),
        ]);
      case _AddKind.scroll:
        _addControls([
          scrollControl(id: _newId('scroll'), x: spot.dx, y: spot.dy),
        ]);
      case _AddKind.desktopLayout:
        _addDesktopLayout();
      case _AddKind.dpad:
        _addDpad();
      case _AddKind.xboxLayout:
        _addXboxLayout();
    }
  }

  void _addDesktopLayout() {
    final name = _uniqueName('Bureau');
    final layout = VirtualLayout(name: name, controls: desktopControls());
    _mutate(() {
      _layouts.add(layout);
      _active = name;
      _selectedId = null;
    });
  }

  void _addXboxLayout() {
    final name = _uniqueName('Manette Xbox');
    final layout = VirtualLayout(name: name, controls: xboxPadControls());
    _mutate(() {
      _layouts.add(layout);
      _active = name;
      _selectedId = null;
    });
  }

  String _uniqueName(String base) {
    if (!_layouts.any((l) => l.name == base)) return base;
    var i = 2;
    while (_layouts.any((l) => l.name == '$base $i')) {
      i += 1;
    }
    return '$base $i';
  }

  Future<void> _newLayout() async {
    final name = await showDialog<String>(
      context: context,
      builder: (dialogContext) =>
          _NewLayoutDialog(initialName: 'Layout ${_layouts.length + 1}'),
    );
    final trimmed = name?.trim() ?? '';
    if (trimmed.isEmpty || !mounted) return;
    final unique = _uniqueName(trimmed);
    final layout = VirtualLayout(name: unique);
    _mutate(() {
      _layouts.add(layout);
      _active = unique;
      _selectedId = null;
    });
  }

  Future<void> _deleteLayout() async {
    if (_layouts.length <= 1) return;
    final name = _active;
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: const Text('Supprimer ce layout ?'),
        content: Text(name ?? ''),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(dialogContext).pop(false),
            child: const Text('Annuler'),
          ),
          FilledButton(
            key: const Key('vc-confirm-delete-layout'),
            onPressed: () => Navigator.of(dialogContext).pop(true),
            child: const Text('Supprimer'),
          ),
        ],
      ),
    );
    if (confirmed != true || !mounted) return;
    _mutate(() {
      _layouts.removeWhere((layout) => layout.name == name);
      _active = _layouts.first.name;
      _selectedId = null;
    });
    await _saveNow();
  }

  void _deleteControl(String id) {
    _mutate(() {
      _layout.controls.removeWhere((control) => control.id == id);
      if (_selectedId == id) _selectedId = null;
    });
  }

  void _moveControl(VirtualControl control, Offset delta, Rect area) {
    if (area.width <= 0 || area.height <= 0) return;
    setState(() {
      final start = _clampedSpot(control, control.x, control.y, area);
      final spot = _clampedSpot(
        control,
        start.dx + delta.dx / area.width,
        start.dy + delta.dy / area.height,
        area,
      );
      control.x = spot.dx;
      control.y = spot.dy;
    });
    _scheduleSave();
  }

  void _resizeControl(VirtualControl control, double deltaPixels) {
    setState(() {
      control.radius = (control.radius + deltaPixels / _surfaceMin)
          .clamp(0.02, 0.28)
          .toDouble();
    });
    _scheduleSave();
  }

  void _setControlKey(VirtualControl control, String label) {
    _mutate(() {
      control.keyLabel = label;
      control.label = label;
    });
  }

  void _setJoystickPattern(VirtualControl control, String pattern) {
    _mutate(() {
      control.keyLabel = pattern;
      control.label = joystickDisplayLabel(pattern);
    });
  }

  void _setMouseMask(VirtualControl control, int mask) {
    _mutate(() {
      control.mouseButton = mask;
      control.label = switch (mask) {
        2 => 'RMB',
        4 => 'MMB',
        _ => 'LMB',
      };
    });
  }

  void _setPadBit(VirtualControl control, int bit) {
    _mutate(() {
      control.padBit = bit;
      control.label = padLabelForBit(bit);
    });
  }

  void _setStickSide(VirtualControl control, PadStickSide side) {
    _mutate(() {
      control.stick = side;
      control.label = side == PadStickSide.left ? 'L' : 'R';
    });
  }

  void _setTriggerSide(VirtualControl control, PadTriggerSide side) {
    _mutate(() {
      control.trigger = side;
      control.label = side == PadTriggerSide.left ? 'LT' : 'RT';
    });
  }

  void _setMacro(VirtualControl control, String sequence) {
    _mutate(() {
      control.keyLabel = sequence;
      control.label = macroDisplayLabel(sequence);
    });
  }

  void _setTurbo(VirtualControl control, bool value) {
    _mutate(() => control.turbo = value);
  }

  void _setToggle(VirtualControl control, bool value) {
    _mutate(() => control.toggle = value);
  }

  void _setScrollMode(VirtualControl control, ScrollMode mode) {
    _mutate(() {
      control.scrollMode = mode;
      control.label = mode == ScrollMode.vertical
          ? 'Scroll'
          : 'Scroll ${scrollModeLabel(mode)}';
    });
  }

  // ---- plans --------------------------------------------------------------

  Future<void> _exportLayout() async {
    final text = VirtualLayoutsData.encodePlan(_layout);
    final action = await showModalBottomSheet<String>(
      context: context,
      backgroundColor: PlanetTheme.surfaceHigh,
      builder: (sheetContext) => SafeArea(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            ListTile(
              key: const Key('vc-export-share'),
              leading: const Icon(Icons.ios_share),
              title: const Text('Partager'),
              subtitle: const Text('Feuille de partage Android'),
              onTap: () => Navigator.of(sheetContext).pop('share'),
            ),
            ListTile(
              key: const Key('vc-export-file'),
              leading: const Icon(Icons.save_alt),
              title: const Text('Enregistrer un fichier JSON'),
              onTap: () => Navigator.of(sheetContext).pop('file'),
            ),
            ListTile(
              key: const Key('vc-export-copy'),
              leading: const Icon(Icons.copy),
              title: const Text('Copier le JSON'),
              onTap: () => Navigator.of(sheetContext).pop('copy'),
            ),
          ],
        ),
      ),
    );
    if (action == null) return;
    switch (action) {
      case 'share':
        if (await _shareText(text)) return;
        await _savePlanFile(text);
        break;
      case 'file':
        await _savePlanFile(text);
        break;
      case 'copy':
        await Clipboard.setData(ClipboardData(text: text));
        _snack('Plan copié dans le presse-papiers');
        break;
    }
  }

  Future<bool> _shareText(String text) async {
    try {
      await _shareChannel.invokeMethod<void>('share', {
        'text': text,
        'subject': 'Plan ${_layout.name} · PlanetDesk',
      });
      return true;
    } on MissingPluginException {
      return false;
    } on PlatformException {
      return false;
    }
  }

  Future<void> _savePlanFile(String text) async {
    try {
      final dir = await HostFiles.downloadDir();
      final stamp = DateTime.now()
          .toIso8601String()
          .replaceAll(':', '-')
          .split('.')
          .first;
      final file = File(
        '${dir.path}${Platform.pathSeparator}planetdesk-plan-$stamp.json',
      );
      await file.writeAsString(text, flush: true);
      _snack('Plan enregistré : ${file.path}');
    } catch (error) {
      _snack('Export impossible : $error');
    }
  }

  Future<void> _importLayout() async {
    var text = await _readPickedPlan();
    text ??= await _askForPlanJson();
    if (text == null || text.trim().isEmpty) return;
    final plans = VirtualLayoutsData.decodePlans(text);
    if (plans == null || plans.isEmpty) {
      _snack('Ce fichier ne contient pas de plan PlanetDesk');
      return;
    }
    _mutate(() {
      for (final plan in plans) {
        plan.name = _uniqueName(plan.name);
        _layouts.add(plan);
      }
      _active = _layouts.last.name;
      _selectedId = null;
    });
    _snack('${plans.length} plan(s) importé(s)');
  }

  Future<String?> _readPickedPlan() async {
    try {
      final file = await HostFiles.pickFile();
      if (file != null && await file.exists()) return file.readAsString();
    } catch (_) {
      // Fall through to the paste dialog.
    }
    return null;
  }

  Future<String?> _askForPlanJson() async {
    final controller = TextEditingController();
    final value = await showDialog<String>(
      context: context,
      builder: (dialogContext) => AlertDialog(
        title: const Text('Importer un plan'),
        content: TextField(
          key: const Key('vc-import-json'),
          controller: controller,
          autofocus: true,
          minLines: 4,
          maxLines: 10,
          decoration: const InputDecoration(
            labelText: 'JSON du plan',
            hintText: '{"format":"planetdesk-vk-plan", ...}',
          ),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(dialogContext).pop(),
            child: const Text('Annuler'),
          ),
          FilledButton(
            key: const Key('vc-import-confirm'),
            onPressed: () => Navigator.of(dialogContext).pop(controller.text),
            child: const Text('Importer'),
          ),
        ],
      ),
    );
    controller.dispose();
    return value;
  }

  void _snack(String message) {
    if (!mounted) return;
    ScaffoldMessenger.maybeOf(
      context,
    )?.showSnackBar(SnackBar(content: Text(message)));
  }

  // ---- build --------------------------------------------------------------

  @override
  Widget build(BuildContext context) {
    if (!_loaded) return const SizedBox.shrink();
    return LayoutBuilder(
      builder: (context, constraints) {
        final area = _controlArea(
          Size(constraints.maxWidth, constraints.maxHeight),
          MediaQuery.paddingOf(context),
        );
        _surfaceMin = math.max(1, math.min(area.width, area.height));
        return Stack(
          clipBehavior: Clip.none,
          children: [
            for (final control in _layout.controls)
              _placeControl(control, area),
            if (_recording)
              _recordingChip()
            else if (_editing)
              ..._editorChrome(context)
            else
              _editChip(),
          ],
        );
      },
    );
  }

  /// The part of the overlay where controls may sit: the remote picture area
  /// with the session rail and system insets removed.
  ///
  /// The layer is stacked over the whole session screen, so it mirrors
  /// `SessionPage`'s layout the same way the keyboard does: the rail sits on
  /// the right in landscape and under the picture in portrait.
  Rect _controlArea(Size size, EdgeInsets safe) {
    if (size.width <= 0 || size.height <= 0) return Rect.zero;
    final landscape = size.width > size.height;
    if (landscape) {
      final left = safe.left;
      final top = safe.top;
      final right = math.max(
        left + 1,
        size.width - safe.right - widget.railWidth,
      );
      final bottom = math.max(top + 1, size.height - safe.bottom);
      return Rect.fromLTRB(left, top, right, bottom);
    }
    final left = safe.left;
    final top = math.max(safe.top + 1, safe.top + widget.topChromeHeight);
    final right = math.max(left + 1, size.width - safe.right);
    final bottom = math.max(
      top + 1,
      size.height - safe.bottom - widget.railHeight,
    );
    return Rect.fromLTRB(left, top, right, bottom);
  }

  /// Clamps a normalized centre so the whole circle stays inside [area].
  Offset _clampedSpot(VirtualControl control, double x, double y, Rect area) {
    final half = math.max(28.0, control.radius * 2 * _surfaceMin) / 2;
    return Offset(
      _clampAxis(x, half, area.width),
      _clampAxis(y, half, area.height),
    );
  }

  static double _clampAxis(double value, double half, double extent) {
    if (extent <= 0) return 0.5;
    if (half * 2 >= extent) return 0.5;
    final edge = half / extent;
    return value.clamp(edge, 1 - edge).toDouble();
  }

  Widget _placeControl(VirtualControl control, Rect area) {
    final diameter = math.max(28.0, control.radius * 2 * _surfaceMin);
    final selected = _editing && _selectedId == control.id;
    final spot = _clampedSpot(control, control.x, control.y, area);
    return Positioned(
      key: ValueKey('vc-control-${control.id}'),
      left: area.left + spot.dx * area.width - diameter / 2,
      top: area.top + spot.dy * area.height - diameter / 2,
      width: diameter,
      height: diameter,
      child: _VirtualControlView(
        control: control,
        diameter: diameter,
        editing: _editing,
        selected: selected,
        onSelect: () => setState(() => _selectedId = control.id),
        onMove: (delta) => _moveControl(control, delta, area),
        onResize: (delta) => _resizeControl(control, delta),
        onKey: _key,
        onMouseButton: _mouseButton,
        onJoystick: (labels) => _joystick(control, labels),
        onMacro: () => _playMacro(control),
        onScroll: (dx, dy) => widget.onScroll?.call(dx, dy),
        onPadButton: (down) =>
            down ? _pad.press(control.padBit) : _pad.release(control.padBit),
        onPadStick: (x, y) => _pad.setStick(control.stick, x, y),
        onPadTrigger: (value) => _pad.setTrigger(control.trigger, value),
      ),
    );
  }

  /// Small, faint corner button: it must stay reachable without covering
  /// the game. Full strength only while editing.
  Widget _editChip() {
    return Positioned(
      left: 4,
      top: 4,
      child: SafeArea(
        child: Opacity(
          opacity: _editing ? 1 : 0.35,
          child: Material(
            color: Colors.black.withValues(alpha: 0.4),
            shape: const CircleBorder(),
            child: InkWell(
              key: const Key('vc-edit-toggle'),
              customBorder: const CircleBorder(),
              onTap: _toggleEditing,
              child: const Padding(
                padding: EdgeInsets.all(6),
                child: Icon(
                  Icons.tune,
                  size: 16,
                  color: Colors.white,
                  semanticLabel: 'Edit controls',
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _recordingChip() {
    return Positioned(
      left: 0,
      right: 0,
      top: 12,
      child: SafeArea(
        child: Center(
          child: Material(
            color: Colors.black.withValues(alpha: 0.82),
            borderRadius: BorderRadius.circular(20),
            child: Padding(
              padding: const EdgeInsets.fromLTRB(14, 4, 4, 4),
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  const Icon(
                    Icons.fiber_manual_record,
                    color: Colors.red,
                    size: 14,
                  ),
                  const SizedBox(width: 8),
                  Text(
                    'Macro : ${_recorder.steps.length} étape(s)',
                    style: const TextStyle(color: Colors.white, fontSize: 12),
                  ),
                  const SizedBox(width: 8),
                  TextButton(
                    key: const Key('vc-record-stop'),
                    onPressed: () => _stopRecording(),
                    child: const Text('Arrêter'),
                  ),
                  IconButton(
                    key: const Key('vc-record-cancel'),
                    tooltip: 'Annuler',
                    onPressed: () => _stopRecording(save: false),
                    icon: const Icon(
                      Icons.close,
                      size: 18,
                      color: Colors.white70,
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }

  List<Widget> _editorChrome(BuildContext context) {
    return [
      Positioned(
        left: 0,
        right: 0,
        top: 0,
        child: SafeArea(
          bottom: false,
          child: Material(
            color: Colors.black.withValues(alpha: 0.82),
            child: SizedBox(
              height: 56,
              child: SingleChildScrollView(
                scrollDirection: Axis.horizontal,
                child: Row(
                  children: [
                    IconButton(
                      key: const Key('vc-edit-toggle'),
                      tooltip: 'Terminer',
                      onPressed: _toggleEditing,
                      icon: const Icon(Icons.check, color: Colors.white),
                    ),
                    _layoutPicker(),
                    IconButton(
                      key: const Key('vc-add-key'),
                      tooltip: 'Ajouter une touche',
                      onPressed: _addKey,
                      icon: const Icon(
                        Icons.keyboard_outlined,
                        color: Colors.white,
                      ),
                    ),
                    PopupMenuButton<_AddKind>(
                      key: const Key('vc-add-menu'),
                      tooltip: 'Ajouter un contrôle',
                      color: PlanetTheme.surfaceHigh,
                      icon: const Icon(
                        Icons.add_circle_outline,
                        color: Colors.white,
                      ),
                      onSelected: _addFromMenu,
                      itemBuilder: (context) => const [
                        PopupMenuItem(
                          value: _AddKind.key,
                          child: Text('Touche clavier'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.joystickWasd,
                          child: Text('Joystick WASD'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.joystickArrows,
                          child: Text('Joystick flèches'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.mouseLeft,
                          child: Text('Clic gauche'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.mouseRight,
                          child: Text('Clic droit'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.mouseMiddle,
                          child: Text('Clic milieu'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.padA,
                          child: Text('Manette A'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.padB,
                          child: Text('Manette B'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.padX,
                          child: Text('Manette X'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.padY,
                          child: Text('Manette Y'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.padLeftBumper,
                          child: Text('Manette LB'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.padRightBumper,
                          child: Text('Manette RB'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.padStart,
                          child: Text('Manette Start'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.padBack,
                          child: Text('Manette Back'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.padStickLeft,
                          child: Text('Stick gauche'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.padStickRight,
                          child: Text('Stick droit'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.padTriggerLeft,
                          child: Text('Gâchette LT'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.padTriggerRight,
                          child: Text('Gâchette RT'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.macro,
                          child: Text('Macro'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.scroll,
                          child: Text('Molette de défilement'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.dpad,
                          child: Text('Croix directionnelle'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.desktopLayout,
                          child: Text('Layout bureau'),
                        ),
                        PopupMenuItem(
                          value: _AddKind.xboxLayout,
                          child: Text('Layout manette Xbox'),
                        ),
                      ],
                    ),
                    IconButton(
                      key: const Key('vc-new-layout'),
                      tooltip: 'Nouveau layout',
                      onPressed: _newLayout,
                      icon: const Icon(
                        Icons.note_add_outlined,
                        color: Colors.white,
                      ),
                    ),
                    IconButton(
                      key: const Key('vc-save'),
                      tooltip: 'Enregistrer',
                      onPressed: _saveNow,
                      icon: const Icon(
                        Icons.save_outlined,
                        color: Colors.white,
                      ),
                    ),
                    IconButton(
                      key: const Key('vc-export'),
                      tooltip: 'Exporter le layout',
                      onPressed: _exportLayout,
                      icon: const Icon(Icons.ios_share, color: Colors.white),
                    ),
                    IconButton(
                      key: const Key('vc-import'),
                      tooltip: 'Importer un layout',
                      onPressed: _importLayout,
                      icon: const Icon(
                        Icons.file_download_outlined,
                        color: Colors.white,
                      ),
                    ),
                    IconButton(
                      key: const Key('vc-delete-layout'),
                      tooltip: 'Supprimer le layout',
                      onPressed: _layouts.length > 1 ? _deleteLayout : null,
                      icon: const Icon(
                        Icons.delete_outline,
                        color: Colors.white,
                      ),
                    ),
                    const Padding(
                      padding: EdgeInsets.symmetric(horizontal: 10),
                      child: Text(
                        'Glissez pour déplacer · poignée pour redimensionner',
                        style: TextStyle(color: Colors.white54, fontSize: 12),
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
      if (_selected != null) _settingsBar(),
    ];
  }

  Widget _layoutPicker() {
    return Container(
      margin: const EdgeInsets.symmetric(horizontal: 6),
      padding: const EdgeInsets.symmetric(horizontal: 10),
      decoration: BoxDecoration(
        color: Colors.white.withValues(alpha: 0.08),
        borderRadius: BorderRadius.circular(10),
      ),
      child: DropdownButtonHideUnderline(
        child: DropdownButton<String>(
          key: const Key('vc-layout-picker'),
          value: _active,
          dropdownColor: PlanetTheme.surfaceHigh,
          style: const TextStyle(color: Colors.white, fontSize: 13),
          iconEnabledColor: Colors.white,
          items: [
            for (final layout in _layouts)
              DropdownMenuItem(value: layout.name, child: Text(layout.name)),
          ],
          onChanged: (value) {
            if (value != null) _selectLayout(value);
          },
        ),
      ),
    );
  }

  Widget _settingsBar() {
    final control = _selected;
    if (control == null) return const SizedBox.shrink();
    return Positioned(
      left: 0,
      right: 0,
      bottom: 0,
      child: SafeArea(
        top: false,
        child: Material(
          color: Colors.black.withValues(alpha: 0.86),
          child: SizedBox(
            height: 58,
            child: SingleChildScrollView(
              scrollDirection: Axis.horizontal,
              child: Row(
                children: [
                  const SizedBox(width: 14),
                  Text(
                    control.label,
                    style: const TextStyle(
                      color: Colors.white,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  const SizedBox(width: 18),
                  ..._settingsFor(control),
                  IconButton(
                    key: const Key('vc-delete-control'),
                    tooltip: 'Supprimer le contrôle',
                    onPressed: () => _deleteControl(control.id),
                    icon: const Icon(
                      Icons.delete_outline,
                      color: PlanetTheme.danger,
                    ),
                  ),
                  const SizedBox(width: 12),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }

  List<Widget> _settingsFor(VirtualControl control) {
    switch (control.kind) {
      case VirtualControlKind.key:
        return [
          const Text(
            'Touche',
            style: TextStyle(color: Colors.white70, fontSize: 12),
          ),
          const SizedBox(width: 8),
          _dropdown(
            key: const Key('vc-key-picker'),
            value: control.keyLabel,
            items: kVirtualKeyLabels,
            onChanged: (value) => _setControlKey(control, value),
          ),
          const SizedBox(width: 10),
          _toggleChip(
            key: const Key('vc-turbo-toggle'),
            label: 'Turbo',
            value: control.turbo,
            onChanged: (value) => _setTurbo(control, value),
          ),
          const SizedBox(width: 6),
          _toggleChip(
            key: const Key('vc-toggle-toggle'),
            label: 'Verrou',
            value: control.toggle,
            onChanged: (value) => _setToggle(control, value),
          ),
        ];
      case VirtualControlKind.joystick:
        return [
          const Text(
            'Touches',
            style: TextStyle(color: Colors.white70, fontSize: 12),
          ),
          const SizedBox(width: 8),
          _dropdown(
            key: const Key('vc-joystick-picker'),
            value: control.keyLabel,
            items: kJoystickPatterns,
            width: 170,
            labelFor: joystickDisplayLabel,
            onChanged: (value) => _setJoystickPattern(control, value),
          ),
        ];
      case VirtualControlKind.mouse:
        return [
          const Text(
            'Bouton',
            style: TextStyle(color: Colors.white70, fontSize: 12),
          ),
          const SizedBox(width: 8),
          _dropdown(
            key: const Key('vc-mouse-picker'),
            value: switch (control.mouseButton) {
              2 => 'Droit',
              4 => 'Milieu',
              _ => 'Gauche',
            },
            items: const ['Gauche', 'Droit', 'Milieu'],
            onChanged: (value) => _setMouseMask(control, switch (value) {
              'Droit' => 2,
              'Milieu' => 4,
              _ => 1,
            }),
          ),
        ];
      case VirtualControlKind.padButton:
        return [
          const Text(
            'Bouton',
            style: TextStyle(color: Colors.white70, fontSize: 12),
          ),
          const SizedBox(width: 8),
          _dropdown(
            key: const Key('vc-pad-picker'),
            value: padLabelForBit(control.padBit),
            items: kPadButtonBits.keys.toList(),
            onChanged: (value) =>
                _setPadBit(control, kPadButtonBits[value] ?? PadBits.a),
          ),
        ];
      case VirtualControlKind.padStick:
        return [
          const Text(
            'Stick',
            style: TextStyle(color: Colors.white70, fontSize: 12),
          ),
          const SizedBox(width: 8),
          _dropdown(
            key: const Key('vc-stick-picker'),
            value: control.stick == PadStickSide.left ? 'Gauche' : 'Droit',
            items: const ['Gauche', 'Droit'],
            onChanged: (value) => _setStickSide(
              control,
              value == 'Droit' ? PadStickSide.right : PadStickSide.left,
            ),
          ),
        ];
      case VirtualControlKind.padTrigger:
        return [
          const Text(
            'Gâchette',
            style: TextStyle(color: Colors.white70, fontSize: 12),
          ),
          const SizedBox(width: 8),
          _dropdown(
            key: const Key('vc-trigger-picker'),
            value: control.trigger == PadTriggerSide.left ? 'Gauche' : 'Droite',
            items: const ['Gauche', 'Droite'],
            onChanged: (value) => _setTriggerSide(
              control,
              value == 'Droite' ? PadTriggerSide.right : PadTriggerSide.left,
            ),
          ),
        ];
      case VirtualControlKind.macro:
        return [
          const Text(
            'Séquence',
            style: TextStyle(color: Colors.white70, fontSize: 12),
          ),
          const SizedBox(width: 8),
          _dropdown(
            key: const Key('vc-macro-picker'),
            value: control.keyLabel,
            items: kMacroPresets,
            width: 190,
            labelFor: macroDisplayLabel,
            onChanged: (value) => _setMacro(control, value),
          ),
          const SizedBox(width: 8),
          TextButton.icon(
            key: const Key('vc-macro-record'),
            onPressed: () => _startRecording(control),
            icon: const Icon(Icons.fiber_manual_record, size: 14),
            label: const Text('Enregistrer'),
          ),
          if (control.macroDelays.isNotEmpty)
            Text(
              '${control.macroDelays.length} délai(s)',
              style: const TextStyle(color: Colors.white54, fontSize: 11),
            ),
        ];
      case VirtualControlKind.scroll:
        return [
          const Text(
            'Axes',
            style: TextStyle(color: Colors.white70, fontSize: 12),
          ),
          const SizedBox(width: 8),
          _dropdown(
            key: const Key('vc-scroll-mode'),
            value: scrollModeLabel(control.scrollMode),
            items: [
              for (final mode in ScrollMode.values) scrollModeLabel(mode),
            ],
            onChanged: (value) => _setScrollMode(
              control,
              ScrollMode.values.firstWhere(
                (mode) => scrollModeLabel(mode) == value,
              ),
            ),
          ),
          const SizedBox(width: 10),
          const Text(
            'Glissez pour faire défiler',
            style: TextStyle(color: Colors.white70, fontSize: 12),
          ),
        ];
    }
  }

  Widget _toggleChip({
    required Key key,
    required String label,
    required bool value,
    required ValueChanged<bool> onChanged,
  }) {
    return FilterChip(
      key: key,
      label: Text(label),
      selected: value,
      onSelected: onChanged,
      visualDensity: VisualDensity.compact,
      labelStyle: const TextStyle(color: Colors.white, fontSize: 12),
      selectedColor: PlanetTheme.accent.withValues(alpha: 0.7),
      backgroundColor: Colors.white.withValues(alpha: 0.08),
      checkmarkColor: Colors.white,
      side: BorderSide(color: Colors.white.withValues(alpha: 0.25)),
    );
  }

  Widget _dropdown({
    required Key key,
    required String value,
    required List<String> items,
    required ValueChanged<String> onChanged,
    double width = 140,
    String Function(String value)? labelFor,
  }) {
    final safeValue = items.contains(value) ? value : items.first;
    return SizedBox(
      width: width,
      child: DropdownButton<String>(
        key: key,
        value: safeValue,
        isExpanded: true,
        dropdownColor: PlanetTheme.surfaceHigh,
        style: const TextStyle(color: Colors.white, fontSize: 13),
        iconEnabledColor: Colors.white,
        items: [
          for (final item in items)
            DropdownMenuItem(
              value: item,
              child: Text(labelFor?.call(item) ?? item),
            ),
        ],
        onChanged: (next) {
          if (next != null) onChanged(next);
        },
      ),
    );
  }
}

enum _AddKind {
  key,
  joystickWasd,
  joystickArrows,
  mouseLeft,
  mouseRight,
  mouseMiddle,
  padA,
  padB,
  padX,
  padY,
  padLeftBumper,
  padRightBumper,
  padStart,
  padBack,
  padStickLeft,
  padStickRight,
  padTriggerLeft,
  padTriggerRight,
  macro,
  scroll,
  dpad,
  desktopLayout,
  xboxLayout,
}

class _NewLayoutDialog extends StatefulWidget {
  const _NewLayoutDialog({required this.initialName});

  final String initialName;

  @override
  State<_NewLayoutDialog> createState() => _NewLayoutDialogState();
}

class _NewLayoutDialogState extends State<_NewLayoutDialog> {
  late final TextEditingController _controller;

  @override
  void initState() {
    super.initState();
    _controller = TextEditingController(text: widget.initialName);
  }

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('Nouveau layout'),
      content: TextField(
        key: const Key('vc-layout-name'),
        controller: _controller,
        autofocus: true,
        decoration: const InputDecoration(labelText: 'Nom'),
        onSubmitted: (value) => Navigator.of(context).pop(value),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Annuler'),
        ),
        FilledButton(
          key: const Key('vc-create-layout'),
          onPressed: () => Navigator.of(context).pop(_controller.text),
          child: const Text('Créer'),
        ),
      ],
    );
  }
}

/// One on-screen control. In play mode it listens to a finger; in editor mode
/// it responds to drags and exposes a resize handle.
class _VirtualControlView extends StatefulWidget {
  const _VirtualControlView({
    required this.control,
    required this.diameter,
    required this.editing,
    required this.selected,
    required this.onSelect,
    required this.onMove,
    required this.onResize,
    required this.onKey,
    required this.onMouseButton,
    required this.onJoystick,
    required this.onMacro,
    required this.onScroll,
    required this.onPadButton,
    required this.onPadStick,
    required this.onPadTrigger,
  });

  final VirtualControl control;
  final double diameter;
  final bool editing;
  final bool selected;
  final VoidCallback onSelect;
  final ValueChanged<Offset> onMove;
  final ValueChanged<double> onResize;
  final void Function(int scancode, bool down) onKey;
  final void Function(int mask, bool down) onMouseButton;
  final ValueChanged<List<String>> onJoystick;
  final VoidCallback onMacro;
  final void Function(int dx, int dy) onScroll;
  final ValueChanged<bool> onPadButton;
  final void Function(double x, double y) onPadStick;
  final ValueChanged<int> onPadTrigger;

  @override
  State<_VirtualControlView> createState() => _VirtualControlViewState();
}

class _VirtualControlViewState extends State<_VirtualControlView> {
  bool _pressed = false;
  Offset _knob = Offset.zero;
  int? _pointer;

  /// Turbo repeat and the latched state of a toggle key.
  Timer? _repeat;
  bool _latched = false;

  /// Wheel travel that has not become a notch yet.
  double _scrollRun = 0;
  double _scrollRunX = 0;

  /// Analog trigger position, 0..1.
  double _triggerValue = 0;

  double get _radius => widget.diameter / 2;

  Offset _centered(Offset local) {
    var offset = local - Offset(_radius, _radius);
    final length = offset.distance;
    if (length > _radius) offset = offset * (_radius / length);
    return offset;
  }

  bool get _isStick =>
      widget.control.kind == VirtualControlKind.joystick ||
      widget.control.kind == VirtualControlKind.padStick;
  bool get _isToggleKey =>
      widget.control.kind == VirtualControlKind.key && widget.control.toggle;

  void _down(PointerDownEvent event) {
    if (_pointer != null) return;
    _pointer = event.pointer;
    final offset = _centered(event.localPosition);
    setState(() {
      _pressed = true;
      _knob = offset;
    });
    switch (widget.control.kind) {
      case VirtualControlKind.key:
        if (widget.control.toggle) {
          _latched = !_latched;
          final scancode = scancodeForLabel(widget.control.keyLabel);
          if (scancode != null) widget.onKey(scancode, _latched);
          _pressed = _latched;
          return;
        }
        final scancode = scancodeForLabel(widget.control.keyLabel);
        if (scancode != null) widget.onKey(scancode, true);
        if (widget.control.turbo && scancode != null) {
          _repeat?.cancel();
          _repeat = Timer.periodic(const Duration(milliseconds: 70), (_) {
            widget.onKey(scancode, false);
            widget.onKey(scancode, true);
          });
        }
      case VirtualControlKind.mouse:
        widget.onMouseButton(widget.control.mouseButton, true);
      case VirtualControlKind.joystick:
        widget.onJoystick(
          joystickLabels(widget.control.keyLabel, offset, _radius),
        );
      case VirtualControlKind.padButton:
        widget.onPadButton(true);
      case VirtualControlKind.padStick:
        _sendStick(offset);
      case VirtualControlKind.padTrigger:
        _triggerDownY = event.localPosition.dy;
        _setTriggerFrom(event.localPosition);
      case VirtualControlKind.macro:
        widget.onMacro();
      case VirtualControlKind.scroll:
        _scrollRun = 0;
    }
  }

  void _move(PointerMoveEvent event) {
    if (_pointer != event.pointer) return;
    final offset = _centered(event.localPosition);
    setState(() => _knob = offset);
    switch (widget.control.kind) {
      case VirtualControlKind.joystick:
        widget.onJoystick(
          joystickLabels(widget.control.keyLabel, offset, _radius),
        );
      case VirtualControlKind.padStick:
        _sendStick(offset);
      case VirtualControlKind.scroll:
        _emitScroll(event.delta);
      case VirtualControlKind.padTrigger:
        _setTriggerFrom(event.localPosition);
      case VirtualControlKind.key:
      case VirtualControlKind.mouse:
      case VirtualControlKind.padButton:
      case VirtualControlKind.macro:
        break;
    }
  }

  void _sendStick(Offset offset) {
    if (_radius <= 0) return;
    widget.onPadStick(
      (offset.dx / _radius).clamp(-1.0, 1.0).toDouble(),
      // Screen Y grows down; XInput Y grows up.
      (-offset.dy / _radius).clamp(-1.0, 1.0).toDouble(),
    );
  }

  /// Where the finger landed on a trigger.
  double _triggerDownY = 0;

  /// A touch anywhere pulls the trigger fully: games often ignore a half
  /// pull, and mapping the touch height to the value made taps near the top
  /// register as nothing. Sliding up from the touch point eases it off.
  void _setTriggerFrom(Offset local) {
    final eased = ((_triggerDownY - local.dy) / widget.diameter).clamp(0.0, 1.0);
    final value = (1.0 - eased).toDouble();
    final rounded = (value * 255).round();
    if (rounded == (_triggerValue * 255).round()) return;
    setState(() => _triggerValue = value);
    widget.onPadTrigger(rounded);
  }

  void _emitScroll(Offset delta) {
    switch (widget.control.scrollMode) {
      case ScrollMode.vertical:
        _scrollRunX = 0;
        _scrollRun += delta.dy;
        break;
      case ScrollMode.directional:
        _scrollRun += delta.dy;
        _scrollRunX += delta.dx;
        break;
      case ScrollMode.oneWay:
        if (delta.dy.abs() >= delta.dx.abs()) {
          _scrollRun += delta.dy;
        } else {
          _scrollRunX += delta.dx;
        }
        break;
    }
    while (_scrollRun.abs() >= 24) {
      final direction = _scrollRun.isNegative ? -1 : 1;
      _scrollRun -= direction * 24;
      widget.onScroll(0, direction * 120);
    }
    while (_scrollRunX.abs() >= 24) {
      final direction = _scrollRunX.isNegative ? -1 : 1;
      _scrollRunX -= direction * 24;
      widget.onScroll(direction * 120, 0);
    }
  }

  void _up(PointerEvent event) {
    if (_pointer != event.pointer) return;
    _release(notify: true);
  }

  void _release({required bool notify}) {
    _pointer = null;
    _repeat?.cancel();
    _repeat = null;
    _scrollRun = 0;
    _scrollRunX = 0;
    _triggerValue = 0;
    if (!_pressed) return;
    if (notify) {
      setState(() {
        _pressed = false;
        _knob = Offset.zero;
      });
    } else {
      _pressed = false;
      _knob = Offset.zero;
    }
    switch (widget.control.kind) {
      case VirtualControlKind.key:
        if (_isToggleKey) {
          if (notify) {
            setState(() {
              _pressed = _latched;
              _knob = Offset.zero;
            });
          }
          return;
        }
        final scancode = scancodeForLabel(widget.control.keyLabel);
        if (scancode != null) widget.onKey(scancode, false);
      case VirtualControlKind.mouse:
        widget.onMouseButton(widget.control.mouseButton, false);
      case VirtualControlKind.joystick:
        widget.onJoystick(const <String>[]);
      case VirtualControlKind.padButton:
        widget.onPadButton(false);
      case VirtualControlKind.padStick:
        widget.onPadStick(0, 0);
      case VirtualControlKind.padTrigger:
        widget.onPadTrigger(0);
      case VirtualControlKind.macro:
      case VirtualControlKind.scroll:
        break;
    }
  }

  @override
  void dispose() {
    if (_isToggleKey && _latched) {
      final scancode = scancodeForLabel(widget.control.keyLabel);
      if (scancode != null) widget.onKey(scancode, false);
    }
    _release(notify: false);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final child = Stack(
      clipBehavior: Clip.none,
      alignment: Alignment.center,
      children: [
        _surface(),
        if (widget.editing)
          Positioned(
            right: -2,
            bottom: -2,
            child: GestureDetector(
              onPanUpdate: (details) =>
                  widget.onResize((details.delta.dx + details.delta.dy) / 2),
              child: Container(
                width: 22,
                height: 22,
                decoration: BoxDecoration(
                  color: PlanetTheme.accent,
                  shape: BoxShape.circle,
                  border: Border.all(color: Colors.white, width: 1.5),
                ),
                child: const Icon(
                  Icons.open_in_full,
                  size: 11,
                  color: Colors.white,
                ),
              ),
            ),
          ),
      ],
    );

    if (widget.editing) {
      return GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: widget.onSelect,
        onPanStart: (_) => widget.onSelect(),
        onPanUpdate: (details) => widget.onMove(details.delta),
        child: child,
      );
    }

    return Listener(
      behavior: HitTestBehavior.opaque,
      onPointerDown: _down,
      onPointerMove: _move,
      onPointerUp: _up,
      onPointerCancel: _up,
      child: child,
    );
  }

  Widget _surface() {
    final control = widget.control;
    final diameter = widget.diameter;
    if (_isPadControl(control)) return _padSurface(control, diameter);
    final face = _faceColor(control);
    final active = _pressed;
    return AnimatedContainer(
      duration: const Duration(milliseconds: 90),
      width: diameter,
      height: diameter,
      decoration: BoxDecoration(
        shape: BoxShape.circle,
        color: active ? PlanetTheme.accent.withValues(alpha: 0.9) : face,
        border: Border.all(
          color: widget.selected
              ? Colors.white
              : Colors.white.withValues(alpha: 0.4),
          width: widget.selected ? 2.5 : 1.5,
        ),
        boxShadow: active
            ? [
                BoxShadow(
                  color: PlanetTheme.accent.withValues(alpha: 0.55),
                  blurRadius: 18,
                ),
              ]
            : null,
      ),
      alignment: Alignment.center,
      child: Stack(
        alignment: Alignment.center,
        children: [
          _content(control, diameter),
          if (control.kind == VirtualControlKind.padTrigger && _pressed)
            Positioned(
              left: diameter * 0.22,
              right: diameter * 0.22,
              bottom: diameter * 0.12,
              child: ClipRRect(
                borderRadius: BorderRadius.circular(4),
                child: LinearProgressIndicator(
                  value: _triggerValue,
                  minHeight: 4,
                  backgroundColor: Colors.white24,
                  valueColor: const AlwaysStoppedAnimation(Colors.white),
                ),
              ),
            ),
          if (_isStick && _pressed)
            Transform.translate(
              offset: _knob,
              child: Container(
                width: diameter * 0.32,
                height: diameter * 0.32,
                decoration: BoxDecoration(
                  shape: BoxShape.circle,
                  color: Colors.white.withValues(alpha: 0.8),
                ),
              ),
            ),
        ],
      ),
    );
  }

  /// Every pad kind shares one visual language: white strokes on a translucent
  /// dark face, dimmed at rest so the game stays readable underneath.
  static bool _isPadControl(VirtualControl control) => switch (control.kind) {
    VirtualControlKind.padButton ||
    VirtualControlKind.padStick ||
    VirtualControlKind.padTrigger => true,
    _ => false,
  };

  Widget _padSurface(VirtualControl control, double diameter) {
    final opacity = widget.editing
        ? (widget.selected ? 1.0 : 0.85)
        : (_pressed ? kPadControlPressedOpacity : kPadControlIdleOpacity);
    return AnimatedOpacity(
      duration: const Duration(milliseconds: 90),
      opacity: opacity,
      child: SizedBox(
        width: diameter,
        height: diameter,
        child: CustomPaint(
          painter: _PadGlyphPainter(
            control: control,
            active: _pressed,
            selected: widget.selected,
            triggerValue: _triggerValue,
            knob: _knob,
          ),
        ),
      ),
    );
  }

  Widget _content(VirtualControl control, double diameter) {
    final icon = switch (control.kind) {
      VirtualControlKind.mouse => Icons.mouse,
      VirtualControlKind.joystick => Icons.gamepad,
      _ => null,
    };
    return Column(
      mainAxisAlignment: MainAxisAlignment.center,
      children: [
        if (icon != null)
          Icon(icon, size: diameter * 0.28, color: Colors.white),
        Text(
          control.kind == VirtualControlKind.padTrigger && _pressed
              ? '${(_triggerValue * 100).round()}'
              : control.label,
          textAlign: TextAlign.center,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: TextStyle(
            color: Colors.white,
            fontSize: math.max(9, diameter * 0.16),
            fontWeight: FontWeight.w700,
            height: 1.0,
          ),
        ),
      ],
    );
  }

  Color _faceColor(VirtualControl control) {
    if (control.kind == VirtualControlKind.mouse) {
      return const Color(0xFF2B2F3A);
    }
    return Colors.black.withValues(alpha: 0.5);
  }
}

/// Paints one on-screen pad control as a monochrome Xbox glyph: white stroke
/// and text on a translucent dark face. Colours are intentionally absent so
/// the overlay reads as glass over the game picture.
class _PadGlyphPainter extends CustomPainter {
  _PadGlyphPainter({
    required this.control,
    required this.active,
    required this.selected,
    required this.triggerValue,
    required this.knob,
  });

  final VirtualControl control;
  final bool active;
  final bool selected;

  /// Analog trigger travel, 0..1.
  final double triggerValue;

  /// Current thumb offset in pixels from the stick centre.
  final Offset knob;

  static final Color _fill = Colors.black.withValues(alpha: 0.42);
  static final Color _fillActive = Colors.black.withValues(alpha: 0.58);

  @override
  void paint(Canvas canvas, Size size) {
    final center = size.center(Offset.zero);
    final fill = Paint()
      ..style = PaintingStyle.fill
      ..color = active ? _fillActive : _fill;
    final stroke = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = selected ? 2.5 : 1.5
      ..strokeCap = StrokeCap.round
      ..strokeJoin = StrokeJoin.round
      ..color = Colors.white.withValues(alpha: selected ? 1 : 0.9);

    switch (control.kind) {
      case VirtualControlKind.padButton:
        _paintButton(canvas, size, center, fill, stroke);
      case VirtualControlKind.padTrigger:
        _paintTrigger(canvas, size, center, fill, stroke);
      case VirtualControlKind.padStick:
        _paintStick(canvas, size, center, stroke);
      case VirtualControlKind.key:
      case VirtualControlKind.mouse:
      case VirtualControlKind.joystick:
      case VirtualControlKind.macro:
      case VirtualControlKind.scroll:
        break;
    }
  }

  void _paintButton(
    Canvas canvas,
    Size size,
    Offset center,
    Paint fill,
    Paint stroke,
  ) {
    final bit = control.padBit;
    if (bit == PadBits.leftBumper || bit == PadBits.rightBumper) {
      _paintBumper(canvas, size, center, fill, stroke);
      return;
    }
    canvas.drawCircle(center, size.width * 0.48, fill);
    canvas.drawCircle(center, size.width * 0.48, stroke);
    if (bit == PadBits.up) {
      _paintChevron(canvas, size, center, 0);
    } else if (bit == PadBits.right) {
      _paintChevron(canvas, size, center, math.pi / 2);
    } else if (bit == PadBits.down) {
      _paintChevron(canvas, size, center, math.pi);
    } else if (bit == PadBits.left) {
      _paintChevron(canvas, size, center, -math.pi / 2);
    } else if (bit == PadBits.back) {
      _paintViewIcon(canvas, size, center, stroke);
    } else if (bit == PadBits.start) {
      _paintMenuIcon(canvas, size, center, stroke);
    } else if (bit == PadBits.guide) {
      _paintGuideIcon(canvas, size, center, stroke);
    } else {
      _paintText(canvas, control.label, center, size.width * 0.34);
    }
  }

  void _paintBumper(
    Canvas canvas,
    Size size,
    Offset center,
    Paint fill,
    Paint stroke,
  ) {
    final shape = RRect.fromRectAndRadius(
      Rect.fromCenter(
        center: center,
        width: size.width * 0.98,
        height: size.height * 0.58,
      ),
      Radius.circular(size.height * 0.29),
    );
    canvas.drawRRect(shape, fill);
    canvas.drawRRect(shape, stroke);
    _paintText(canvas, control.label, center, size.width * 0.26);
  }

  void _paintTrigger(
    Canvas canvas,
    Size size,
    Offset center,
    Paint fill,
    Paint stroke,
  ) {
    final width = size.width * 0.68;
    final shapeRect = Rect.fromCenter(
      center: center,
      width: width,
      height: size.height * 0.92,
    );
    final shape = RRect.fromRectAndCorners(
      shapeRect,
      topLeft: Radius.circular(width * 0.5),
      topRight: Radius.circular(width * 0.5),
      bottomLeft: Radius.circular(width * 0.16),
      bottomRight: Radius.circular(width * 0.16),
    );
    canvas.drawRRect(shape, fill);
    if (triggerValue > 0) {
      canvas.save();
      canvas.clipRRect(shape);
      canvas.drawRect(
        Rect.fromLTRB(
          shapeRect.left,
          shapeRect.bottom - shapeRect.height * triggerValue,
          shapeRect.right,
          shapeRect.bottom,
        ),
        Paint()..color = Colors.white.withValues(alpha: 0.3),
      );
      canvas.restore();
    }
    canvas.drawRRect(shape, stroke);
    _paintText(canvas, control.label, center, size.width * 0.2);
  }

  void _paintStick(Canvas canvas, Size size, Offset center, Paint stroke) {
    final ringRadius = size.width * 0.46;
    canvas.drawCircle(
      center,
      ringRadius,
      Paint()..color = Colors.black.withValues(alpha: 0.22),
    );
    canvas.drawCircle(center, ringRadius, stroke);

    final thumbCenter = center + knob * 0.55;
    final thumbRadius = size.width * 0.28;
    canvas.drawCircle(
      thumbCenter,
      thumbRadius,
      Paint()..color = Colors.black.withValues(alpha: active ? 0.6 : 0.42),
    );
    canvas.drawCircle(
      thumbCenter,
      thumbRadius,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.5
        ..color = Colors.white.withValues(alpha: 0.9),
    );
    _paintText(canvas, control.label, thumbCenter, size.width * 0.22);
  }

  void _paintChevron(Canvas canvas, Size size, Offset center, double angle) {
    final arm = size.width * 0.17;
    final path = Path()
      ..moveTo(-arm, arm * 0.7)
      ..lineTo(0, -arm * 0.7)
      ..lineTo(arm, arm * 0.7);
    canvas.save();
    canvas.translate(center.dx, center.dy);
    canvas.rotate(angle);
    canvas.drawPath(
      path,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = math.max(1.5, size.width * 0.055)
        ..strokeCap = StrokeCap.round
        ..strokeJoin = StrokeJoin.round
        ..color = Colors.white,
    );
    canvas.restore();
  }

  void _paintViewIcon(Canvas canvas, Size size, Offset center, Paint stroke) {
    final w = size.width * 0.24;
    final h = size.height * 0.3;
    final offset = size.width * 0.06;
    final radius = Radius.circular(size.width * 0.035);
    canvas.drawRRect(
      RRect.fromRectAndRadius(
        Rect.fromCenter(
          center: center - Offset(offset, offset),
          width: w,
          height: h,
        ),
        radius,
      ),
      stroke,
    );
    canvas.drawRRect(
      RRect.fromRectAndRadius(
        Rect.fromCenter(
          center: center + Offset(offset, offset),
          width: w,
          height: h,
        ),
        radius,
      ),
      stroke,
    );
  }

  void _paintMenuIcon(Canvas canvas, Size size, Offset center, Paint stroke) {
    final half = size.width * 0.16;
    final gap = size.width * 0.085;
    final line = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = math.max(1.5, size.width * 0.05)
      ..strokeCap = StrokeCap.round
      ..color = Colors.white;
    for (var row = -1; row <= 1; row++) {
      final dy = row * gap;
      canvas.drawLine(
        center + Offset(-half, dy),
        center + Offset(half, dy),
        line,
      );
    }
  }

  void _paintGuideIcon(Canvas canvas, Size size, Offset center, Paint stroke) {
    final radius = size.width * 0.3;
    canvas.drawCircle(center, radius, stroke);
    final arm = radius * 0.55;
    canvas.drawLine(
      center + Offset(-arm, -arm),
      center + Offset(arm, arm),
      stroke,
    );
    canvas.drawLine(
      center + Offset(arm, -arm),
      center + Offset(-arm, arm),
      stroke,
    );
  }

  void _paintText(Canvas canvas, String text, Offset center, double fontSize) {
    if (text.isEmpty) return;
    final painter = TextPainter(
      text: TextSpan(
        text: text,
        style: TextStyle(
          color: Colors.white,
          fontSize: fontSize,
          fontWeight: FontWeight.w700,
          height: 1,
        ),
      ),
      textDirection: TextDirection.ltr,
    )..layout();
    painter.paint(
      canvas,
      center - Offset(painter.width / 2, painter.height / 2),
    );
  }

  @override
  bool shouldRepaint(covariant _PadGlyphPainter oldDelegate) =>
      oldDelegate.active != active ||
      oldDelegate.selected != selected ||
      oldDelegate.triggerValue != triggerValue ||
      oldDelegate.knob != knob ||
      oldDelegate.control.kind != control.kind ||
      oldDelegate.control.padBit != control.padBit ||
      oldDelegate.control.label != control.label;
}

/// Aggregates every virtual pad control into one XInput snapshot.
class VirtualPadOutput {
  VirtualPadOutput(this._send);

  static const int index = _virtualPadIndex;

  final void Function(
    int index,
    int buttons,
    int leftTrigger,
    int rightTrigger,
    int thumbLx,
    int thumbLy,
    int thumbRx,
    int thumbRy,
  )
  _send;

  int _buttons = 0;
  int _leftTrigger = 0;
  int _rightTrigger = 0;
  int _leftX = 0;
  int _leftY = 0;
  int _rightX = 0;
  int _rightY = 0;

  void press(int bit) {
    if (bit == 0 || _buttons & bit != 0) return;
    _buttons |= bit;
    _emit();
  }

  void release(int bit) {
    if (bit == 0 || _buttons & bit == 0) return;
    _buttons &= ~bit;
    _emit();
  }

  void setStick(PadStickSide side, double x, double y) {
    final vx = (x.clamp(-1.0, 1.0) * 32767).round();
    final vy = (y.clamp(-1.0, 1.0) * 32767).round();
    if (side == PadStickSide.left) {
      if (vx == _leftX && vy == _leftY) return;
      _leftX = vx;
      _leftY = vy;
    } else {
      if (vx == _rightX && vy == _rightY) return;
      _rightX = vx;
      _rightY = vy;
    }
    _emit();
  }

  /// Analog trigger, 0..255, as XInput reports it.
  void setTrigger(PadTriggerSide side, int value) {
    final next = value.clamp(0, 255);
    if (side == PadTriggerSide.left) {
      if (next == _leftTrigger) return;
      _leftTrigger = next;
    } else {
      if (next == _rightTrigger) return;
      _rightTrigger = next;
    }
    _emit();
  }

  void reset() {
    if (_buttons == 0 &&
        _leftTrigger == 0 &&
        _rightTrigger == 0 &&
        _leftX == 0 &&
        _leftY == 0 &&
        _rightX == 0 &&
        _rightY == 0) {
      return;
    }
    _buttons = 0;
    _leftTrigger = 0;
    _rightTrigger = 0;
    _leftX = 0;
    _leftY = 0;
    _rightX = 0;
    _rightY = 0;
    _emit();
  }

  void _emit() {
    _send(
      index,
      _buttons,
      _leftTrigger,
      _rightTrigger,
      _leftX,
      _leftY,
      _rightX,
      _rightY,
    );
  }
}
