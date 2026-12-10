import 'dart:typed_data';

import 'package:flutter/services.dart';

/// Plays host system audio through the platform audio stack.
///
/// The Rust client delivers already-mixed 16-bit PCM; this class owns the
/// AudioTrack on Android and is a no-op elsewhere (desktop builds still render
/// video without sound for now).
class AudioSink {
  static const _channel = MethodChannel('planetdesk/audio');

  int _rate = 0;
  int _channels = 0;
  bool _writing = false;
  bool _broken = false;

  /// Sample rate and channel count currently open, 0 when closed.
  int get sampleRate => _rate;

  bool get isOpen => _rate > 0;

  /// Opens the sink for [rate]/[channels], reopening when the format changes.
  Future<bool> open(int rate, int channels) async {
    if (_broken || rate <= 0 || channels <= 0) return false;
    if (_rate == rate && _channels == channels) return true;
    try {
      final ok = await _channel.invokeMethod<bool>('start', {
        'sampleRate': rate,
        'channels': channels,
      });
      if (ok != true) {
        _broken = true;
        return false;
      }
      _rate = rate;
      _channels = channels;
      return true;
    } on PlatformException {
      _broken = true;
      return false;
    } on MissingPluginException {
      // Desktop/iOS builds have no AudioTrack host.
      _broken = true;
      return false;
    }
  }

  /// Queues [samples] (interleaved). False when the platform write failed.
  Future<bool> write(Int16List samples) async {
    if (!isOpen || samples.isEmpty || _writing) return false;
    _writing = true;
    try {
      // The platform codec has no Int16List, so send a little-endian byte view.
      final bytes = Uint8List.view(
        samples.buffer,
        samples.offsetInBytes,
        samples.lengthInBytes,
      );
      final written = await _channel.invokeMethod<int>('write', {
        'pcm': bytes,
      });
      return written != null && written >= 0;
    } on PlatformException {
      return false;
    } finally {
      _writing = false;
    }
  }

  /// Buffer health, useful for the debug overlay.
  Future<Map<String, Object?>?> stats() async {
    try {
      return await _channel.invokeMapMethod<String, Object?>('stats');
    } catch (_) {
      return null;
    }
  }

  Future<void> close() async {
    if (!isOpen) return;
    _rate = 0;
    _channels = 0;
    try {
      await _channel.invokeMethod<void>('stop');
    } catch (_) {
      // Nothing to do; the activity is going away.
    }
  }
}
