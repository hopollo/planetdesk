import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/features/session/clipboard_banner.dart';

void main() {
  Future<ScaffoldMessengerState> pumpApp(WidgetTester tester) async {
    await tester.pumpWidget(const MaterialApp(home: Scaffold()));
    return tester.state<ScaffoldMessengerState>(find.byType(ScaffoldMessenger));
  }

  testWidgets('the copy banner leaves by itself after 5 s', (tester) async {
    final messenger = await pumpApp(tester);
    var copied = false;
    showClipboardBanner(messenger, 'hello', onCopy: () => copied = true);
    await tester.pumpAndSettle();
    await tester.pump(const Duration(seconds: 4));
    expect(find.text('Copy'), findsOneWidget);

    await tester.pump(const Duration(seconds: 2));
    await tester.pumpAndSettle();
    expect(find.text('hello'), findsNothing);
    expect(copied, isFalse);
  });

  testWidgets('Copy still works and a new copy replaces the old one', (
    tester,
  ) async {
    final messenger = await pumpApp(tester);
    var copied = '';
    showClipboardBanner(messenger, 'first', onCopy: () => copied = 'first');
    await tester.pumpAndSettle();
    showClipboardBanner(messenger, 'second', onCopy: () => copied = 'second');
    await tester.pumpAndSettle();
    expect(find.text('first'), findsNothing);

    await tester.tap(find.text('Copy'));
    await tester.pumpAndSettle();
    expect(copied, 'second');
    expect(find.text('second'), findsNothing);
  });
}
