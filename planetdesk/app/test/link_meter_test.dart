import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/features/session/link_meter.dart';

Map<String, dynamic> _stats(
  double rtt, {
  String transport = 'lan',
  int kbps = 0,
}) => {'transport': transport, 'rtt_ms': rtt, 'kbps': kbps};

void main() {
  test('bars follow the round trip', () {
    expect(signalBars({}), 0);
    expect(signalBars(_stats(0)), 0);
    expect(signalBars(_stats(20, transport: '')), 0);
    expect(signalBars(_stats(20)), 3);
    expect(signalBars(_stats(100)), 2);
    expect(signalBars(_stats(300)), 1);
  });

  test('bandwidth label', () {
    expect(bandwidthLabel(640, french: false), '640 kbps');
    expect(bandwidthLabel(8100, french: false), '8.1 Mbps');
    expect(bandwidthLabel(8100, french: true), '8,1 Mb/s');
    expect(bandwidthLabel(25000, french: false), '25 Mbps');
  });

  testWidgets('lights 1 red, 2 orange, 3 green', (tester) async {
    final stats = ValueNotifier<Map<String, dynamic>>(_stats(900));
    await tester.pumpWidget(
      MaterialApp(
        home: Center(child: LinkMeter(stats: stats)),
      ),
    );
    List<Color?> colors() => [
      for (var i = 0; i < 3; i++)
        (tester
                    .widget<Container>(find.byKey(ValueKey('signal-bar-$i')))
                    .decoration!
                as BoxDecoration)
            .color,
    ];
    const off = Colors.white24;
    const red = Color(0xFFFF5252);
    const orange = Color(0xFFFFA726);
    const green = Color(0xFF66BB6A);
    expect(colors(), [red, off, off]);
    stats.value = _stats(150);
    await tester.pump();
    expect(colors(), [orange, orange, off]);
    stats.value = _stats(10, kbps: 100000);
    await tester.pump();
    expect(colors(), [green, green, green]);
    stats.value = {..._stats(10), 'fps': 59.6};
    await tester.pump();
    expect(
      tester.widget<Text>(find.byKey(const ValueKey('fps'))).data,
      contains('60'),
    );
    expect(tester.takeException(), isNull);
  });
}
