import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/core/models.dart';

void main() {
  test('a stored device keeps its LAN certificate pin across a reload', () {
    final device = Device(
      id: 'host-1',
      relayId: 'relay-1',
      name: 'Studio',
      os: 'windows',
      online: true,
      address: '10.0.0.5:47820',
      lanCertHash:
          'ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12',
    );

    final restored = Device.fromJson(device.toJson());

    expect(restored.lanCertHash, device.lanCertHash);
    expect(restored.address, '10.0.0.5:47820');
    expect(restored.relayId, 'relay-1');
  });

  test('a device saved before pins existed loads without one', () {
    final restored = Device.fromJson({
      'id': 'host-1',
      'name': 'Studio',
      'os': 'windows',
      'online': true,
      'address': '10.0.0.5:47820',
      'tags': <String>[],
    });

    // No pin must stay "unknown" rather than become an empty string: the
    // controller treats both as "no pin" but only null round-trips cleanly.
    expect(restored.lanCertHash, isNull);
    expect(restored.toJson().containsKey('lanCertHash'), isFalse);
  });

  test('hostVersion round-trips through storage', () {
    final device = Device(
      id: 'host-1',
      name: 'Studio',
      os: 'windows',
      online: true,
      hostVersion: '0.1.14',
    );

    final restored = Device.fromJson(device.toJson());

    expect(restored.hostVersion, '0.1.14');
    expect(hostNeedsUpdate(restored.hostVersion), isFalse);
  });

  test('missing or old host versions need an update', () {
    expect(hostNeedsUpdate(null), isFalse);
    expect(hostNeedsUpdate(''), isFalse);
    expect(hostNeedsUpdate('   '), isFalse);
    expect(hostNeedsUpdate('0.1.13'), isTrue);
    expect(hostNeedsUpdate('0.1.9'), isTrue);
    expect(hostNeedsUpdate('0.0.99'), isTrue);
    expect(hostNeedsUpdate('not-a-version'), isTrue);
  });

  test('current or newer host versions are accepted', () {
    expect(hostNeedsUpdate(kMinHostVersion), isFalse);
    expect(hostNeedsUpdate('0.1.15'), isFalse);
    expect(hostNeedsUpdate('0.2.0'), isFalse);
    expect(hostNeedsUpdate('1.0.0'), isFalse);
    expect(hostNeedsUpdate('v0.1.14'), isFalse);
  });

}
