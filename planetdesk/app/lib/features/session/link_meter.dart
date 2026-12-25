import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';

import '../../core/strings.dart';

/// Link quality as lit bars: 0 no link, 1 poor, 2 fair, 3 good.
///
/// Uses the round trip and not the bitrate: a still screen sends almost
/// nothing over a perfect link. The pong shares the video's queue, so a
/// congested link shows up here as well.
int signalBars(Map<String, dynamic> stats) {
  final transport = stats['transport'];
  final rtt = (stats['rtt_ms'] as num?)?.toDouble() ?? 0;
  if (transport is! String || transport.isEmpty || rtt <= 0) return 0;
  if (rtt < 100) return 3;
  if (rtt < 300) return 2;
  return 1;
}

/// Measured download rate, e.g. `640 kbps` or `8.1 Mbps`.
String bandwidthLabel(int kbps, {required bool french}) {
  if (kbps < 1000) return french ? '$kbps kb/s' : '$kbps kbps';
  final mbps = (kbps / 1000).toStringAsFixed(kbps < 10000 ? 1 : 0);
  return french ? '${mbps.replaceAll('.', ',')} Mb/s' : '$mbps Mbps';
}

/// Signal bars, live bandwidth and frame rate of the session, for the controlling side.
class LinkMeter extends StatelessWidget {
  const LinkMeter({super.key, required this.stats, this.axis = Axis.vertical});

  final ValueListenable<Map<String, dynamic>> stats;
  final Axis axis;

  static const _colors = [
    Colors.white24,
    Color(0xFFFF5252),
    Color(0xFFFFA726),
    Color(0xFF66BB6A),
  ];

  @override
  Widget build(BuildContext context) {
    final strings = PdStrings.of(context);
    return ValueListenableBuilder<Map<String, dynamic>>(
      valueListenable: stats,
      builder: (context, data, _) {
        final bars = signalBars(data);
        final kbps = bars == 0 ? 0 : (data['kbps'] as num?)?.toInt() ?? 0;
        final rate = bandwidthLabel(kbps, french: strings.isFrench);
        final fps = strings.fps(
          bars == 0 ? 0 : (data['fps'] as num?)?.round() ?? 0,
        );
        final signal = Row(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.end,
          children: [
            for (var i = 0; i < 3; i++)
              Container(
                key: ValueKey('signal-bar-$i'),
                width: 2.5,
                height: 4.0 + i * 2.5,
                margin: EdgeInsets.only(left: i == 0 ? 0 : 1.5),
                decoration: BoxDecoration(
                  color: i < bars ? _colors[bars] : _colors[0],
                  borderRadius: BorderRadius.circular(1),
                ),
              ),
          ],
        );
        final bandwidth = FittedBox(
          fit: BoxFit.scaleDown,
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              const Icon(Icons.arrow_downward, size: 7, color: Colors.white70),
              const SizedBox(width: 1),
              Text(
                rate,
                style: const TextStyle(fontSize: 7.5, color: Colors.white),
              ),
            ],
          ),
        );
        return Semantics(
          label: 'Signal $bars/3, $rate, $fps',
          excludeSemantics: true,
          child: SizedBox(
            // Fixed, so the layout does not shift as the rate changes.
            width: axis == Axis.vertical ? 48 : null,
            child: Flex(
              direction: axis,
              mainAxisSize: MainAxisSize.min,
              children: [
                signal,
                const SizedBox(width: 4, height: 2),
                bandwidth,
                const SizedBox(width: 4, height: 1),
                Text(
                  fps,
                  key: const ValueKey('fps'),
                  style: const TextStyle(fontSize: 7.5, color: Colors.white),
                ),
              ],
            ),
          ),
        );
      },
    );
  }
}
