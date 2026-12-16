import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/features/session/virtual_controls_layer.dart';
import 'package:planetdesk/features/session/virtual_controls_model.dart';

Future<void> _pumpLayer(
  WidgetTester tester,
  VirtualLayoutStore store, {
  void Function(int scancode, bool down)? onKey,
  void Function(int dx, int dy)? onScroll,
}) async {
  await tester.pumpWidget(
    MaterialApp(
      home: Scaffold(
        body: VirtualControlsLayer(
          store: store,
          onKey: onKey ?? (_, _) {},
          onMouseButton: (_, _) {},
          onScroll: onScroll,
          onPad: (_, _, _, _, _, _, _, _) {},
        ),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

VirtualLayoutStore _storeWith(List<VirtualControl> controls) {
  return VirtualLayoutStore(
    backend: MemoryVirtualLayoutsBackend()
      ..value = VirtualLayoutsData(
        activeName: 'Test',
        layouts: [VirtualLayout(name: 'Test', controls: controls)],
      ).encode(),
  );
}

/// A store that already holds the shipped layouts with the touch layout picked,
/// so layout tests do not depend on which built-in layout is the default.
VirtualLayoutStore _touchLayoutStore() {
  return VirtualLayoutStore(
    backend: MemoryVirtualLayoutsBackend()
      ..value = VirtualLayoutsData(
        activeName: 'Défaut',
        layouts: defaultVirtualLayouts(),
      ).encode(),
  );
}

Future<void> _pumpLayerAt(
  WidgetTester tester,
  VirtualLayoutStore store,
  Size size, {
  EdgeInsets padding = EdgeInsets.zero,
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.resetPhysicalSize);
  addTearDown(tester.view.resetDevicePixelRatio);
  await tester.pumpWidget(
    MaterialApp(
      home: MediaQuery(
        data: MediaQueryData(size: size, padding: padding),
        child: Scaffold(
          body: VirtualControlsLayer(
            store: store,
            onKey: (_, _) {},
            onMouseButton: (_, _) {},
            onPad: (_, _, _, _, _, _, _, _) {},
          ),
        ),
      ),
    ),
  );
  await tester.pumpAndSettle();
}

void _expectInside(WidgetTester tester, Rect area, Iterable<String> ids) {
  for (final id in ids) {
    final rect = tester.getRect(find.byKey(ValueKey('vc-control-$id')));
    expect(rect.left, greaterThanOrEqualTo(area.left - 0.01), reason: id);
    expect(rect.top, greaterThanOrEqualTo(area.top - 0.01), reason: id);
    expect(rect.right, lessThanOrEqualTo(area.right + 0.01), reason: id);
    expect(rect.bottom, lessThanOrEqualTo(area.bottom + 0.01), reason: id);
  }
}

void main() {
  test('layouts round-trip with multiple names', () {
    final data = VirtualLayoutsData(
      activeName: 'Manette Xbox',
      layouts: defaultVirtualLayouts(),
    );
    final decoded = VirtualLayoutsData.decode(data.encode());
    expect(decoded, isNotNull);
    expect(decoded!.layouts.map((l) => l.name), ['Défaut', 'Manette Xbox']);
    expect(decoded.activeName, 'Manette Xbox');
    final pad = decoded.layouts.last.controls;
    expect(pad.any((c) => c.kind == VirtualControlKind.padButton), isTrue);
    expect(pad.any((c) => c.kind == VirtualControlKind.padStick), isTrue);
    expect(
      pad.where((c) => c.kind == VirtualControlKind.padButton).length,
      greaterThan(8),
    );
  });

  test('joystick labels map directions to keys', () {
    const pattern = 'W+A+S+D';
    expect(joystickLabels(pattern, const Offset(0, -60), 70), ['W']);
    expect(joystickLabels(pattern, const Offset(-60, 0), 70), ['A']);
    expect(joystickLabels(pattern, const Offset(0, 60), 70), ['S']);
    expect(joystickLabels(pattern, const Offset(60, 0), 70), ['D']);
    expect(joystickLabels(pattern, Offset.zero, 70), isEmpty);
  });

  test('macro steps split chords and sequences', () {
    expect(macroSteps('Ctrl+Shift+Esc'), [
      ['Ctrl', 'Shift', 'Esc'],
    ]);
    expect(macroSteps('Ctrl+C, Enter; Win+D'), [
      ['Ctrl', 'C'],
      ['Enter'],
      ['Win', 'D'],
    ]);
    expect(macroSteps(' , '), isEmpty);
    expect(macroDisplayLabel('Ctrl+C, Ctrl+V'), 'Ctrl+C…');
  });

  test('virtual pad sends analog triggers', () {
    final sent = <List<int>>[];
    final pad = VirtualPadOutput(
      (index, buttons, lt, rt, lx, ly, rx, ry) =>
          sent.add([index, buttons, lt, rt, lx, ly, rx, ry]),
    );
    pad.setTrigger(PadTriggerSide.left, 255);
    expect(sent.last[2], 255);
    expect(sent.last[3], 0);
    pad.setTrigger(PadTriggerSide.right, 120);
    expect(sent.last[3], 120);
    pad.reset();
    expect(sent.last.sublist(2, 4), [0, 0]);
  });

  test('file backend persists layouts on disk', () async {
    final dir = await Directory.systemTemp.createTemp('planetdesk-vc-');
    addTearDown(() async {
      if (await dir.exists()) await dir.delete(recursive: true);
    });
    final store = VirtualLayoutStore(
      backend: FileVirtualLayoutsBackend(directory: dir),
    );
    await store.save(
      VirtualLayoutsData(
        activeName: 'Manette Xbox',
        layouts: defaultVirtualLayouts(),
      ),
    );
    final file = File(
      '${dir.path}${Platform.pathSeparator}virtual_control_layouts.json',
    );
    expect(await file.exists(), isTrue);

    final reloaded = await VirtualLayoutStore(
      backend: FileVirtualLayoutsBackend(directory: dir),
    ).load();
    expect(reloaded, isNotNull);
    expect(reloaded!.activeName, 'Manette Xbox');
    expect(reloaded.layouts.map((l) => l.name), ['Défaut', 'Manette Xbox']);
  });

  test('virtual pad merges buttons and sticks into one snapshot', () {
    final sent = <List<int>>[];
    final pad = VirtualPadOutput(
      (index, buttons, lt, rt, lx, ly, rx, ry) =>
          sent.add([index, buttons, lt, rt, lx, ly, rx, ry]),
    );
    pad.press(PadBits.a);
    pad.press(PadBits.b);
    pad.setStick(PadStickSide.left, 1, -1);
    expect(sent.last[0], 1);
    expect(sent.last[1], PadBits.a | PadBits.b);
    expect(sent.last[4], 32767);
    expect(sent.last[5], -32767); // screen down is XInput down
    pad.release(PadBits.a);
    expect(sent.last[1], PadBits.b);
    pad.reset();
    expect(sent.last.sublist(1, 8), [0, 0, 0, 0, 0, 0, 0]);
  });

  testWidgets('editor saves a new key and reloads it from storage', (
    tester,
  ) async {
    final backend = MemoryVirtualLayoutsBackend();
    final store = VirtualLayoutStore(backend: backend);
    await _pumpLayer(tester, store);

    await tester.tap(find.byKey(const Key('vc-edit-toggle')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('vc-add-key')));
    await tester.pumpAndSettle();
    expect(find.text('Enter'), findsWidgets);

    await tester.tap(find.byKey(const Key('vc-save')));
    await tester.pumpAndSettle();
    expect(backend.value, contains('Enter'));

    await tester.pumpWidget(const SizedBox());
    await tester.pumpAndSettle();
    await _pumpLayer(tester, store);
    expect(find.text('Enter'), findsOneWidget);
  });

  testWidgets('multiple named layouts persist across a remount', (
    tester,
  ) async {
    final backend = MemoryVirtualLayoutsBackend();
    final store = VirtualLayoutStore(backend: backend);
    await _pumpLayer(tester, store);

    await tester.tap(find.byKey(const Key('vc-edit-toggle')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('vc-new-layout')));
    await tester.pumpAndSettle();
    await tester.enterText(find.byKey(const Key('vc-layout-name')), 'RPG');
    await tester.tap(find.byKey(const Key('vc-create-layout')));
    await tester.pumpAndSettle();
    expect(find.text('RPG'), findsOneWidget);

    await tester.tap(find.byKey(const Key('vc-add-key')));
    await tester.pumpAndSettle();
    await tester.tap(find.byKey(const Key('vc-save')));
    await tester.pumpAndSettle();
    expect(backend.value, contains('RPG'));

    await tester.pumpWidget(const SizedBox());
    await tester.pumpAndSettle();
    await _pumpLayer(tester, store);
    await tester.tap(find.byKey(const Key('vc-edit-toggle')));
    await tester.pumpAndSettle();
    expect(find.text('RPG'), findsOneWidget);
    expect(find.text('Enter'), findsWidgets);
  });

  testWidgets('default controls stay inside the landscape video area', (
    tester,
  ) async {
    await _pumpLayerAt(
      tester,
      _touchLayoutStore(),
      const Size(1920, 1200),
      padding: const EdgeInsets.only(right: 24, bottom: 12),
    );

    // Rail: 100 dp on the right; safe insets remove another 24/12.
    const area = Rect.fromLTRB(0, 0, 1920 - 24 - 100, 1200 - 12);
    _expectInside(tester, area, const [
      'default-wasd',
      'default-lmb',
      'default-rmb',
      'default-space',
      'default-shift',
    ]);
  });

  testWidgets('toggle key latches until tapped again', (tester) async {
    final sent = <bool>[];
    final store = _storeWith([
      VirtualControl(
        id: 'toggle-shift',
        kind: VirtualControlKind.key,
        label: 'Shift',
        keyLabel: 'Shift',
        x: 0.5,
        y: 0.5,
        radius: 0.08,
        toggle: true,
      ),
    ]);
    await _pumpLayer(tester, store, onKey: (_, down) => sent.add(down));

    final control = find.byKey(const ValueKey('vc-control-toggle-shift'));
    await tester.tap(control);
    await tester.pump();
    expect(sent, [true]);

    await tester.tap(control);
    await tester.pump();
    expect(sent, [true, false]);
  });

  testWidgets('scroll control emits wheel notches while dragging', (
    tester,
  ) async {
    final scrolls = <List<int>>[];
    final store = _storeWith([
      scrollControl(id: 'wheel', x: 0.5, y: 0.5, radius: 0.08),
    ]);
    await _pumpLayer(
      tester,
      store,
      onScroll: (dx, dy) => scrolls.add([dx, dy]),
    );

    await tester.drag(
      find.byKey(const ValueKey('vc-control-wheel')),
      const Offset(0, 60),
    );
    await tester.pumpAndSettle();
    expect(scrolls, [
      [0, 120],
      [0, 120],
    ]);
  });

  testWidgets('directional scroll control sends horizontal notches', (
    tester,
  ) async {
    final scrolls = <List<int>>[];
    final store = _storeWith([
      scrollControl(
        id: 'wheel',
        x: 0.5,
        y: 0.5,
        radius: 0.08,
        mode: ScrollMode.directional,
      ),
    ]);
    await _pumpLayer(
      tester,
      store,
      onScroll: (dx, dy) => scrolls.add([dx, dy]),
    );

    await tester.drag(
      find.byKey(const ValueKey('vc-control-wheel')),
      const Offset(80, 0),
    );
    await tester.pumpAndSettle();
    expect(scrolls, [
      [120, 0],
      [120, 0],
      [120, 0],
    ]);
  });

  testWidgets('macro control plays a chord through the key sink', (
    tester,
  ) async {
    final events = <String>[];
    final store = _storeWith([
      macroControl(id: 'copy', sequence: 'Ctrl+C', x: 0.5, y: 0.5),
    ]);
    await _pumpLayer(
      tester,
      store,
      onKey: (scancode, down) => events.add('$scancode:${down ? 1 : 0}'),
    );

    await tester.tap(find.byKey(const ValueKey('vc-control-copy')));
    for (var i = 0; i < 8; i++) {
      await tester.pump(const Duration(milliseconds: 40));
    }
    expect(events, ['29:1', '46:1', '46:0', '29:0']);
  });

  testWidgets('trigger control pulls fully on touch and eases off upward', (tester) async {
    final pads = <List<int>>[];
    final store = _storeWith([
      padTriggerControl(
        id: 'rt',
        trigger: PadTriggerSide.right,
        x: 0.5,
        y: 0.5,
      ),
    ]);
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: VirtualControlsLayer(
            store: store,
            onKey: (_, _) {},
            onMouseButton: (_, _) {},
            onPad: (index, buttons, lt, rt, lx, ly, rx, ry) =>
                pads.add([index, buttons, lt, rt, lx, ly, rx, ry]),
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    final gesture = await tester.startGesture(
      tester.getCenter(find.byKey(const ValueKey('vc-control-rt'))),
    );
    await tester.pump();
    // Any touch is a full pull, so a quick tap always registers in games.
    expect(pads.last[3], 255);

    final box = tester.getRect(find.byKey(const ValueKey('vc-control-rt')));
    await gesture.moveTo(Offset(box.center.dx, box.center.dy - box.height / 2));
    await tester.pump();
    final half = pads.last[3];
    expect(half, greaterThan(100));
    expect(half, lessThan(160));

    await gesture.moveTo(Offset(box.center.dx, box.bottom + 10));
    await tester.pump();
    expect(pads.last[3], 255);

    await gesture.up();
    await tester.pump();
    expect(pads.last[3], 0);
  });

  testWidgets('default controls stay inside the portrait video area', (
    tester,
  ) async {
    await _pumpLayerAt(
      tester,
      _touchLayoutStore(),
      const Size(1200, 1920),
      padding: const EdgeInsets.only(top: 24, bottom: 20),
    );

    // Status strip: 56 dp below the top inset; rail: 88 dp above the bottom.
    const area = Rect.fromLTRB(0, 24 + 56, 1200, 1920 - 20 - 88);
    _expectInside(tester, area, const [
      'default-wasd',
      'default-lmb',
      'default-rmb',
      'default-space',
      'default-shift',
    ]);
  });

  testWidgets('a fresh install opens on the Xbox pad layout', (tester) async {
    await _pumpLayerAt(
      tester,
      VirtualLayoutStore(backend: MemoryVirtualLayoutsBackend()),
      const Size(1920, 1200),
    );

    expect(find.byKey(const ValueKey('vc-control-pad-a')), findsOneWidget);
    expect(find.byKey(const ValueKey('vc-control-default-wasd')), findsNothing);
  });

  testWidgets('dragging clamps a control to the video area', (tester) async {
    await _pumpLayerAt(
      tester,
      _touchLayoutStore(),
      const Size(960, 600),
    );
    await tester.tap(find.byKey(const Key('vc-edit-toggle')));
    await tester.pumpAndSettle();

    const area = Rect.fromLTRB(0, 0, 960 - 100, 600);
    final control = find.byKey(const ValueKey('vc-control-default-rmb'));
    await tester.drag(control, const Offset(4000, 4000));
    await tester.pumpAndSettle();
    _expectInside(tester, area, const ['default-rmb']);

    // The settings bar appears over the selected control's bottom edge, so
    // start the reverse drag near its top.
    final pinned = tester.getRect(control);
    await tester.dragFrom(
      Offset(pinned.center.dx, pinned.top + 4),
      const Offset(-4000, -4000),
    );
    await tester.pumpAndSettle();
    _expectInside(tester, area, const ['default-rmb']);
  });
}
