import 'package:flutter/material.dart';

import '../../core/device_sync.dart';
import '../../core/models.dart';
import '../../core/wol.dart';

/// Sends a Wake-on-LAN packet for [device] and tells the user what happened.
/// Tries the local network first, and always also asks the relay so an online
/// PC of the same account on the target's network can send the magic packet.
Future<void> wakeDevice(BuildContext context, Device device) async {
  final messenger = ScaffoldMessenger.of(context);
  var ok = false;
  try {
    ok = await sendWake(device.mac ?? '', broadcast: device.broadcast);
  } catch (e) {
    debugPrint('wake ${device.name} failed: $e');
  }
  final relayId = device.relayId;
  final relayed = relayId != null &&
      relayId.isNotEmpty &&
      DeviceSync.instance.wake(relayId);
  final sent = ok || relayed;
  messenger.showSnackBar(
    SnackBar(
      content: Text(
        sent
            ? relayed
                ? 'Wake request sent to ${device.name}. If it is on another network, an online PC on the same network will send it.'
                : 'Wake signal sent to ${device.name}. It works only on the same network.'
            : 'Could not send the wake signal.',
      ),
    ),
  );
}
