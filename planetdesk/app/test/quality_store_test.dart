import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/core/models.dart';
import 'package:planetdesk/core/quality_store.dart';

void main() {
  test('a saved quality survives a round trip', () {
    for (final q in const [
      LanQuality(QualityPreset.ultra, null),
      LanQuality(QualityPreset.quality, 42000),
    ]) {
      expect(LanQuality.fromJson(q.toJson()), q);
    }
  });

  test('a damaged or unknown saved quality is ignored', () {
    expect(LanQuality.fromJson(null), isNull);
    expect(LanQuality.fromJson({'preset': 'gone'}), isNull);
    expect(
      LanQuality.fromJson({'preset': 'ultra', 'customKbps': 999999999}),
      const LanQuality(QualityPreset.ultra, kMaxBitrateKbps),
    );
  });
}
