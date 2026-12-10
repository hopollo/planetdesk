import 'package:flutter/services.dart';

/// Receives physical gamepad snapshots from [MainActivity].
///
/// Android maps every controller to the XInput layout before sending, so the
/// values can go straight to the native session: `buttons` is the protocol
/// bitmask, triggers are 0..255 and sticks -32768..32767. Snapshots are only
/// forwarded when something actually changed, keeping stick noise off the wire.
typedef GamepadStateCallback =
    void Function(
      int index,
      int buttons,
      int leftTrigger,
      int rightTrigger,
      int thumbLx,
      int thumbLy,
      int thumbRx,
      int thumbRy,
    );

class GamepadInput {
  GamepadInput(this._onState);

  static const _channel = MethodChannel('planetdesk/gamepad');

  final GamepadStateCallback _onState;
  final Map<int, List<int>> _last = {};
  bool _active = false;

  /// Starts capturing controllers. Events outside a session are ignored by
  /// Android, so gamepad buttons keep working for the app itself when idle.
  Future<void> start() async {
    if (_active) return;
    _active = true;
    _channel.setMethodCallHandler(_handle);
    try {
      await _channel.invokeMethod<void>('setActive', {'active': true});
    } catch (_) {
      // A desktop build has no Android handler; gamepad playback is optional.
    }
  }

  Future<void> stop() async {
    if (!_active) return;
    _active = false;
    try {
      await _channel.invokeMethod<void>('setActive', {'active': false});
    } catch (_) {}
    _channel.setMethodCallHandler(null);
    _last.clear();
  }

  Future<dynamic> _handle(MethodCall call) async {
    if (call.method != 'state') return null;
    final map = call.arguments is Map ? call.arguments as Map : null;
    if (map == null) return null;
    int read(String key) => (map[key] as num?)?.toInt() ?? 0;

    final index = read('index');
    final values = <int>[
      read('buttons'),
      read('leftTrigger'),
      read('rightTrigger'),
      read('thumbLx'),
      read('thumbLy'),
      read('thumbRx'),
      read('thumbRy'),
    ];
    final previous = _last[index];
    if (previous != null && _same(previous, values)) return null;
    _last[index] = values;
    _onState(
      index,
      values[0],
      values[1],
      values[2],
      values[3],
      values[4],
      values[5],
      values[6],
    );
    return null;
  }

  static bool _same(List<int> a, List<int> b) {
    for (var i = 0; i < a.length; i++) {
      if (a[i] != b[i]) return false;
    }
    return true;
  }
}
