import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/core/models.dart';

void main() {
  test('automatic frame rate follows the real screen rate', () {
    expect(autoFrameRate(60), 60);
    expect(autoFrameRate(75), 60);
    expect(autoFrameRate(90), 90);
    expect(autoFrameRate(119.88), 120);
    expect(autoFrameRate(144), 120);
    // A screen that reports nothing.
    expect(autoFrameRate(0), 60);
  });

  test('fast streams get more bitrate on the same network only', () {
    const p = QualityPreset.performance;
    expect(presetBitrateKbps(p, 60, lan: true), 8100);
    expect(presetBitrateKbps(p, 90, lan: true), 10100);
    expect(presetBitrateKbps(p, 120, lan: true), 12200);
    expect(presetBitrateKbps(p, 144, lan: true), 12200);
    expect(presetBitrateKbps(p, 30, lan: true), 8100);
    expect(presetBitrateKbps(p, 120, lan: false), 8100);
  });

  group('snapBitrateKbps', () {
    test('rounds to the 0.1 Mbps grid', () {
      expect(snapBitrateKbps(8123), 8100);
      expect(snapBitrateKbps(8251), 8300);
      expect(snapBitrateKbps(9999), 10000);
    });

    test('clamps to the offered range', () {
      expect(snapBitrateKbps(0), kMinBitrateKbps);
      expect(snapBitrateKbps(-5000), kMinBitrateKbps);
      expect(snapBitrateKbps(1e9), kMaxBitrateKbps);
    });

    test('every preset fits inside the free-form range', () {
      for (final preset in QualityPreset.values) {
        expect(
          preset.bitrateKbps,
          inInclusiveRange(kMinBitrateKbps, kMaxBitrateKbps),
        );
        expect(
          snapBitrateKbps(preset.bitrateKbps.toDouble()),
          preset.bitrateKbps,
        );
      }
    });
  });

  group('bitrateLabel', () {
    test('shows one decimal below 10 Mbps', () {
      expect(bitrateLabel(2500), '2.5 Mbps');
      expect(bitrateLabel(8100), '8.1 Mbps');
      expect(bitrateLabel(1000), '1.0 Mbps');
    });

    test('shows whole Mbps from 10 up', () {
      expect(bitrateLabel(16000), '16 Mbps');
      expect(bitrateLabel(99500), '100 Mbps');
      expect(bitrateLabel(100000), '100 Mbps');
    });
  });
}
