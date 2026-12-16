import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/core/models.dart';
import 'package:planetdesk/core/wol.dart';

void main() {
  test('magic packet is 6x 0xff then the MAC 16 times', () {
    final p = magicPacket('AA:bb-cc:01:02:03')!;
    expect(p.length, 102);
    expect(p.sublist(0, 6), List.filled(6, 0xff));
    for (var r = 0; r < 16; r++) {
      expect(p.sublist(6 + r * 6, 12 + r * 6), [0xaa, 0xbb, 0xcc, 1, 2, 3]);
    }
  });

  test('bad MAC gives no packet', () {
    expect(magicPacket(''), isNull);
    expect(magicPacket('aa:bb'), isNull);
    expect(magicPacket('zz:bb:cc:dd:ee:ff'), isNull);
  });

  test('canWake only for offline PCs with a MAC', () {
    Device d({required bool online, String? mac}) =>
        Device(id: 'x', name: 'PC', os: 'windows', online: online, mac: mac);
    expect(d(online: false, mac: 'aa:bb:cc:dd:ee:ff').canWake, isTrue);
    expect(d(online: true, mac: 'aa:bb:cc:dd:ee:ff').canWake, isFalse);
    expect(d(online: false).canWake, isFalse);
    expect(d(online: false, mac: '').canWake, isFalse);
  });

  test('mac survives json round trip', () {
    final d = Device(
      id: 'x',
      name: 'PC',
      os: 'windows',
      online: false,
      mac: 'aa:bb:cc:dd:ee:ff',
      broadcast: '192.168.1.255',
    );
    final back = Device.fromJson(d.toJson());
    expect(back.mac, d.mac);
    expect(back.broadcast, d.broadcast);
  });
}
