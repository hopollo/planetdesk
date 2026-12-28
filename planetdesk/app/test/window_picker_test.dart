import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/core/strings.dart';
import 'package:planetdesk/features/session/window_picker.dart';

void main() {
  late ValueNotifier<Map<String, dynamic>> stats;
  late List<Map<String, dynamic>> windows;
  late List<int> selected;
  late int refreshes;

  setUp(() {
    stats = ValueNotifier({'window_supported': true, 'window_lists': 0});
    windows = [];
    selected = [];
    refreshes = 0;
  });

  Future<void> pump(WidgetTester tester) => tester.pumpWidget(
    MaterialApp(
      home: Scaffold(
        body: WindowPicker(
          stats: stats,
          loadWindows: () => windows,
          onRefresh: () => refreshes++,
          onSelect: selected.add,
        ),
      ),
    ),
  );

  testWidgets('is hidden when the PC cannot capture windows', (tester) async {
    stats.value = {'connected': true};
    await pump(tester);
    expect(find.text('Whole screen'), findsNothing);
    expect(refreshes, 0);
  });

  testWidgets('is hidden from a view-only viewer', (tester) async {
    stats.value = {'window_supported': true, 'view_only': true};
    await pump(tester);
    expect(find.text('Whole screen'), findsNothing);
  });

  testWidgets('lists, refreshes and selects windows', (tester) async {
    await pump(tester);
    expect(refreshes, 1);

    windows = [
      {
        'id': 7,
        'title': 'Notes',
        'app': 'notepad',
        'width': 800,
        'height': 600,
        'minimized': true,
      },
    ];
    stats.value = {...stats.value, 'window_lists': 1};
    await tester.pump();
    expect(find.text('notepad · 800 × 600 · minimized'), findsOneWidget);
    expect(
      tester.getTopLeft(find.text('Whole screen')).dy,
      lessThan(tester.getTopLeft(find.text('Notes')).dy),
    );

    await tester.tap(find.text('Notes'));
    await tester.tap(find.text('Whole screen'));
    await tester.tap(find.byIcon(Icons.refresh));
    expect(selected, [7, 0]);
    expect(refreshes, 2);
  });

  test('every host status has an English and a French notice', () {
    for (final status in ['closed', 'failed', 'minimized', 'secure']) {
      final en = const PdStrings(false).windowStatus(status);
      final fr = const PdStrings(true).windowStatus(status);
      expect(en, isNotNull);
      expect(fr, isNotNull);
      expect(fr, isNot(en));
    }
    expect(const PdStrings(false).windowStatus(''), isNull);
  });
}
