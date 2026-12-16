import 'dart:io';
import 'dart:typed_data';

/// Builds the 102-byte Wake-on-LAN magic packet for [mac]
/// (`aa:bb:cc:dd:ee:ff` or `aa-bb-...`). Returns null for a bad address.
Uint8List? magicPacket(String mac) {
  final hex = mac.replaceAll(RegExp(r'[:\-\s]'), '');
  if (!RegExp(r'^[0-9a-fA-F]{12}$').hasMatch(hex)) return null;
  final bytes = [
    for (var i = 0; i < 12; i += 2)
      int.parse(hex.substring(i, i + 2), radix: 16),
  ];
  final out = Uint8List(102);
  out.fillRange(0, 6, 0xff);
  for (var r = 0; r < 16; r++) {
    out.setRange(6 + r * 6, 12 + r * 6, bytes);
  }
  return out;
}

/// Sends the magic packet to the PC's subnet broadcast and the global
/// broadcast, on ports 9 and 7. Only reaches a PC on the same network.
Future<bool> sendWake(String mac, {String? broadcast}) async {
  final packet = magicPacket(mac);
  if (packet == null) return false;
  final targets = <InternetAddress>{InternetAddress('255.255.255.255')};
  final b = InternetAddress.tryParse(broadcast ?? '');
  if (b != null && b.type == InternetAddressType.IPv4) targets.add(b);
  final socket = await RawDatagramSocket.bind(InternetAddress.anyIPv4, 0);
  try {
    socket.broadcastEnabled = true;
    var sent = false;
    for (var i = 0; i < 3; i++) {
      for (final t in targets) {
        for (final port in const [9, 7]) {
          if (socket.send(packet, t, port) > 0) sent = true;
        }
      }
      await Future<void>.delayed(const Duration(milliseconds: 100));
    }
    return sent;
  } finally {
    socket.close();
  }
}
