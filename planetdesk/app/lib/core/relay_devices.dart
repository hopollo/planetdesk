import 'dart:convert';
import 'dart:ffi';

import 'package:ffi/ffi.dart';
import 'package:flutter/foundation.dart';

import 'native_library.dart';

/// Relay address passed at build time (`--dart-define=PD_RELAY=host:port`).
///
/// Both the phone and the PC must use the same relay. Empty disables the
/// relay: no account device list and no remote session.
const String kRelayAddress = String.fromEnvironment(
  'PD_RELAY',
  defaultValue: 'ns3131722.ip-51-75-128.eu:47821',
);

typedef _StartC =
    Pointer<Void> Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);
typedef _StartD =
    Pointer<Void> Function(Pointer<Utf8>, Pointer<Utf8>, Pointer<Utf8>);
typedef _PollC = Int32 Function(Pointer<Void>, Pointer<Uint8>, IntPtr);
typedef _PollD = int Function(Pointer<Void>, Pointer<Uint8>, int);
typedef _StringC = Int32 Function(Pointer<Void>, Pointer<Utf8>);
typedef _StringD = int Function(Pointer<Void>, Pointer<Utf8>);
typedef _HandleC = Int32 Function(Pointer<Void>);
typedef _HandleD = int Function(Pointer<Void>);
typedef _RenameC =
    Int32 Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>);
typedef _RenameD = int Function(Pointer<Void>, Pointer<Utf8>, Pointer<Utf8>);
typedef _StopC = Void Function(Pointer<Void>);
typedef _StopD = void Function(Pointer<Void>);

/// Push-only device list for the signed-in account, backed by the relay.
///
/// The relay re-sends the list on every change, so there is no polling of a
/// cloud database and no presence timer: [poll] wakes the UI only when a
/// snapshot actually changed. Rename and forget use the same socket, which
/// keeps them ordered with the list updates they cause.
class RelayDevices {
  RelayDevices._(this._lib);

  factory RelayDevices.create() => RelayDevices._(openNativeLibrary());

  static const int _initialCapacity = 64 * 1024;

  final DynamicLibrary _lib;
  Pointer<Void> _handle = nullptr;
  Pointer<Uint8> _buffer = nullptr;
  int _capacity = 0;

  bool get isOpen => _handle != nullptr;

  /// Starts the signed-in subscription. Returns false when the loaded Rust
  /// library predates the device-list ABI, in which case the app keeps its
  /// local list only.
  bool start({
    required String relay,
    required String uid,
    required String token,
  }) {
    stop();
    if (kIsWeb) return false;
    final Pointer<Void> handle;
    final Pointer<Utf8> relayText = relay.toNativeUtf8();
    final Pointer<Utf8> uidText = uid.toNativeUtf8();
    final Pointer<Utf8> tokenText = token.toNativeUtf8();
    try {
      final start = _lib.lookupFunction<_StartC, _StartD>('pd_devices_start');
      handle = start(relayText, uidText, tokenText);
    } catch (e) {
      debugPrint('relay device list unavailable: $e');
      return false;
    } finally {
      malloc.free(relayText);
      malloc.free(uidText);
      malloc.free(tokenText);
    }
    _handle = handle;
    if (_handle == nullptr) return false;
    _capacity = _initialCapacity;
    _buffer = malloc<Uint8>(_capacity);
    return true;
  }

  /// Returns the newest snapshot, or null when nothing changed.
  ///
  /// Shape: `{"seq": 3, "live": true, "error": null, "list": [...]}`.
  Map<String, dynamic>? poll() {
    if (_handle == nullptr) return null;
    final _PollD poll;
    try {
      poll = _lib.lookupFunction<_PollC, _PollD>('pd_devices_poll');
    } catch (e) {
      debugPrint('relay device list poll unavailable: $e');
      return null;
    }
    var written = poll(_handle, _buffer, _capacity);
    if (written < 0) {
      // Negative means "bytes needed", so grow once and retry.
      final needed = -written;
      if (needed > _capacity) {
        malloc.free(_buffer);
        _capacity = needed + 1024;
        _buffer = malloc<Uint8>(_capacity);
        written = poll(_handle, _buffer, _capacity);
      }
    }
    if (written <= 0) return null;
    try {
      final text = utf8.decode(_buffer.asTypedList(written));
      return jsonDecode(text) as Map<String, dynamic>;
    } catch (e) {
      debugPrint('relay device list payload invalid: $e');
      return null;
    }
  }

  /// Refreshes the account token. The native side reconnects only when the
  /// token really changed, so calling this on a timer is cheap.
  void setToken(String token) {
    if (_handle == nullptr || token.isEmpty) return;
    final _StringD setToken;
    try {
      setToken = _lib.lookupFunction<_StringC, _StringD>(
        'pd_devices_set_token',
      );
    } catch (e) {
      debugPrint('relay device list token update unavailable: $e');
      return;
    }
    final text = token.toNativeUtf8();
    try {
      setToken(_handle, text);
    } finally {
      malloc.free(text);
    }
  }

  /// Asks the relay for the list again, e.g. after a manual refresh.
  void refresh() {
    if (_handle == nullptr) return;
    try {
      _lib.lookupFunction<_HandleC, _HandleD>('pd_devices_refresh')(_handle);
    } catch (e) {
      debugPrint('relay device list refresh unavailable: $e');
    }
  }

  /// Renames a PC of this account. The relay answers with a new list, so the
  /// caller does not update the store locally.
  bool rename(String id, String name) {
    if (_handle == nullptr || id.trim().isEmpty) return false;
    final _RenameD rename;
    try {
      rename = _lib.lookupFunction<_RenameC, _RenameD>('pd_devices_rename');
    } catch (e) {
      debugPrint('relay device rename unavailable: $e');
      return false;
    }
    final idText = id.toNativeUtf8();
    final nameText = name.toNativeUtf8();
    try {
      return rename(_handle, idText, nameText) != 0;
    } finally {
      malloc.free(idText);
      malloc.free(nameText);
    }
  }

  /// Removes a stale PC from the account registry.
  bool forget(String id) {
    if (_handle == nullptr || id.trim().isEmpty) return false;
    final _StringD forget;
    try {
      forget = _lib.lookupFunction<_StringC, _StringD>('pd_devices_forget');
    } catch (e) {
      debugPrint('relay device forget unavailable: $e');
      return false;
    }
    final idText = id.toNativeUtf8();
    try {
      return forget(_handle, idText) != 0;
    } finally {
      malloc.free(idText);
    }
  }

  /// Asks the relay to wake a sleeping PC through another online PC of this
  /// account on the same subnet. Returns true when the request was queued.
  bool wake(String id) {
    if (_handle == nullptr || id.trim().isEmpty) return false;
    final _StringD wake;
    try {
      wake = _lib.lookupFunction<_StringC, _StringD>('pd_devices_wake');
    } catch (e) {
      debugPrint('relay device wake unavailable: $e');
      return false;
    }
    final idText = id.toNativeUtf8();
    try {
      return wake(_handle, idText) != 0;
    } finally {
      malloc.free(idText);
    }
  }

  void stop() {
    if (_handle != nullptr) {
      try {
        _lib.lookupFunction<_StopC, _StopD>('pd_devices_stop')(_handle);
      } catch (e) {
        debugPrint('relay device list stop unavailable: $e');
      }
      _handle = nullptr;
    }
    if (_buffer != nullptr) {
      malloc.free(_buffer);
      _buffer = nullptr;
      _capacity = 0;
    }
  }
}
