import 'dart:typed_data';

import 'package:flutter/services.dart';

/// Captures the phone microphone (48 kHz mono, 20 ms frames) on Android.
///
/// [start] returns "ok", "denied" (no RECORD_AUDIO) or "failed"/"unsupported".
class MicSource {
  static const _channel = MethodChannel('planetdesk/mic');

  void Function(Int16List pcm)? _onPcm;

  bool get isRunning => _onPcm != null;

  Future<String> start(void Function(Int16List pcm) onPcm) async {
    _channel.setMethodCallHandler((call) async {
      if (call.method != 'pcm') return;
      final bytes = call.arguments as Uint8List;
      // Copy into an aligned buffer: the codec's view may start at an odd offset.
      final pcm = Int16List(bytes.lengthInBytes ~/ 2);
      Uint8List.view(pcm.buffer).setAll(0, bytes.sublist(0, pcm.lengthInBytes));
      _onPcm?.call(pcm);
    });
    _onPcm = onPcm;
    try {
      final result = await _channel.invokeMethod<String>('start') ?? 'failed';
      if (result != 'ok') _onPcm = null;
      return result;
    } on MissingPluginException {
      _onPcm = null;
      return 'unsupported';
    } on PlatformException {
      _onPcm = null;
      return 'failed';
    }
  }

  Future<void> stop() async {
    if (_onPcm == null) return;
    _onPcm = null;
    try {
      await _channel.invokeMethod<void>('stop');
    } catch (_) {}
  }
}
