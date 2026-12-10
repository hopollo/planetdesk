import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/core/models.dart';

void main() {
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
