import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/features/session/virtual_mouse.dart';

void main() {
  late List<String> events;

  setUp(() => events = <String>[]);

  Widget mouse({required bool expanded}) {
    return VirtualMouse(
      expanded: expanded,
      onExpand: () => events.add('expand'),
      onCollapse: () => events.add('collapse'),
      onDrag: (d) => events.add('drag ${d.dx},${d.dy}'),
      onDragStart: () => events.add('dragStart'),
      onDragEnd: () => events.add('dragEnd'),
    );
  }

  Widget buttons({bool roller = false}) {
    return MaterialApp(
      home: Scaffold(
        body: Center(
          child: VirtualMouseButtons(
            roller: roller,
            onButton: (mask, down) =>
                events.add('${down ? 'down' : 'up'} $mask'),
            onScroll: (dy) => events.add('scroll $dy'),
            onDrag: (d) => events.add('drag ${d.dx},${d.dy}'),
          ),
        ),
      ),
    );
  }

  Widget host({required bool expanded}) {
    return MaterialApp(
      home: Scaffold(
        body: Center(child: mouse(expanded: expanded)),
      ),
    );
  }

  testWidgets('collapsed mouse is a bubble that expands when tapped', (
    tester,
  ) async {
    await tester.pumpWidget(host(expanded: false));

    expect(tester.getSize(find.byType(VirtualMouse)), VirtualMouse.puckSize);
    expect(find.byIcon(Icons.mouse_outlined), findsOneWidget);
    expect(find.byIcon(Icons.close), findsNothing);

    await tester.tap(find.byIcon(Icons.mouse_outlined));
    expect(events, ['expand']);
  });

  testWidgets('expanded mouse shows the puck and collapses from its close X', (
    tester,
  ) async {
    await tester.pumpWidget(host(expanded: true));

    expect(tester.getSize(find.byType(VirtualMouse)), VirtualMouse.layoutSize);
    expect(find.byIcon(Icons.close), findsOneWidget);

    await tester.tap(find.byIcon(Icons.close));
    expect(events, ['collapse']);
  });

  testWidgets('left and right buttons press and release', (tester) async {
    await tester.pumpWidget(buttons());

    final left = await tester.startGesture(
      tester.getCenter(find.byKey(const Key('vm-left'))),
    );
    await tester.pump();
    await left.up();
    await tester.pump();

    final right = await tester.startGesture(
      tester.getCenter(find.byKey(const Key('vm-right'))),
    );
    await tester.pump();
    await right.up();
    await tester.pump();

    expect(events, ['down 1', 'up 1', 'down 2', 'up 2']);
  });

  testWidgets('roller centre tap is a middle click', (tester) async {
    await tester.pumpWidget(buttons(roller: true));

    await tester.tap(find.byKey(const Key('vm-roller')));
    await tester.pump();

    expect(events, ['down 4', 'up 4']);
  });

  testWidgets('roller ends scroll up and down', (tester) async {
    await tester.pumpWidget(buttons(roller: true));
    final top = tester.getTopLeft(find.byKey(const Key('vm-roller')));

    await tester.tapAt(top + const Offset(15, 10));
    await tester.pump();
    await tester.tapAt(top + const Offset(15, 100));
    await tester.pump();

    expect(events, ['scroll -120', 'scroll 120']);
  });

  testWidgets('dragging the pad reports travel and start/end', (tester) async {
    await tester.pumpWidget(host(expanded: true));

    final gesture = await tester.startGesture(
      tester.getCenter(find.byKey(const Key('vm-pad'))),
    );
    await tester.pump();
    await gesture.moveBy(const Offset(12, -9));
    await tester.pump();
    await gesture.up();
    await tester.pump();

    expect(events.first, 'dragStart');
    expect(events, contains('drag 12.0,-9.0'));
    expect(events.last, 'dragEnd');
  });

  testWidgets('puck can be dragged while collapsed', (tester) async {
    await tester.pumpWidget(host(expanded: false));

    final gesture = await tester.startGesture(
      tester.getCenter(find.byType(VirtualMouse)),
    );
    await tester.pump();
    await gesture.moveBy(const Offset(30, 20));
    await tester.pump();
    await gesture.up();
    await tester.pump();

    expect(events, isNot(contains('expand')));
    expect(events.first, 'dragStart');
    expect(events, contains(startsWith('drag ')));
    expect(events.last, 'dragEnd');
  });

  testWidgets('touches on the mouse never reach the layer underneath', (
    tester,
  ) async {
    final hits = <String>[];

    Widget stacked({required bool expanded}) {
      return MaterialApp(
        home: Scaffold(
          body: Stack(
            children: [
              Positioned.fill(
                child: Listener(
                  behavior: HitTestBehavior.opaque,
                  onPointerDown: (_) => hits.add('video'),
                  child: const ColoredBox(color: Colors.black),
                ),
              ),
              Center(child: mouse(expanded: expanded)),
            ],
          ),
        ),
      );
    }

    await tester.pumpWidget(stacked(expanded: false));
    final bubble = tester.getCenter(find.byType(VirtualMouse));
    await tester.tapAt(bubble);
    await tester.pump();
    expect(hits, isEmpty);

    await tester.pumpWidget(stacked(expanded: true));
    // The cursor padding is empty space but still belongs to the widget.
    final corner = tester.getTopLeft(find.byType(VirtualMouse));
    await tester.tapAt(corner + const Offset(2, 2));
    await tester.pump();
    expect(hits, isEmpty);
  });
}
