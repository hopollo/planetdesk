import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:ffi/ffi.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

import 'account.dart';
import 'models.dart';
import 'native_library.dart';
import 'relay_devices.dart';

typedef _StartC = Pointer<Void> Function(Pointer<Utf8>);
typedef _StartD = Pointer<Void> Function(Pointer<Utf8>);
typedef _StartRemoteC =
    Pointer<Void> Function(
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
    );
typedef _StartRemoteD =
    Pointer<Void> Function(
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
    );
typedef _DialC =
    Pointer<Void> Function(
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
    );
typedef _DialD =
    Pointer<Void> Function(
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
      Pointer<Utf8>,
    );
typedef _StopC = Void Function(Pointer<Void>);
typedef _StopD = void Function(Pointer<Void>);
typedef _PollC =
    Int32 Function(
      Pointer<Void>,
      Pointer<Uint8>,
      IntPtr,
      Pointer<Uint32>,
      Pointer<Uint32>,
      Pointer<Uint64>,
    );
typedef _PollD =
    int Function(
      Pointer<Void>,
      Pointer<Uint8>,
      int,
      Pointer<Uint32>,
      Pointer<Uint32>,
      Pointer<Uint64>,
    );
typedef _SizeC = IntPtr Function(Pointer<Void>);
typedef _SizeD = int Function(Pointer<Void>);
typedef _StatusC = Int32 Function(Pointer<Void>, Pointer<Utf8>, IntPtr);
typedef _StatusD = int Function(Pointer<Void>, Pointer<Utf8>, int);
typedef _ControlRequestC = Int32 Function(Pointer<Void>);
typedef _ControlRequestD = int Function(Pointer<Void>);
typedef _ControlRespondC = Int32 Function(Pointer<Void>, Uint64, Int32);
typedef _ControlRespondD = int Function(Pointer<Void>, int, int);
typedef _PointerC = Int32 Function(Pointer<Void>, Float, Float, Uint32);
typedef _PointerD = int Function(Pointer<Void>, double, double, int);
typedef _PointerRelC = Int32 Function(Pointer<Void>, Int32, Int32, Uint32);
typedef _PointerRelD = int Function(Pointer<Void>, int, int, int);
typedef _KeyC = Int32 Function(Pointer<Void>, Uint32, Int32, Uint32);
typedef _KeyD = int Function(Pointer<Void>, int, int, int);
typedef _GamepadC =
    Int32 Function(
      Pointer<Void>,
      Uint32,
      Uint32,
      Uint32,
      Uint32,
      Int32,
      Int32,
      Int32,
      Int32,
    );
typedef _GamepadD =
    int Function(
      Pointer<Void>,
      int,
      int,
      int,
      int,
      int,
      int,
      int,
      int,
    );
typedef _ScrollC = Int32 Function(Pointer<Void>, Int32, Int32);
typedef _MicC = Int32 Function(Pointer<Void>, Pointer<Int16>, IntPtr);
typedef _MicD = int Function(Pointer<Void>, Pointer<Int16>, int);
typedef _ScrollD = int Function(Pointer<Void>, int, int);
typedef _SystemC = Int32 Function(Pointer<Void>, Int32);
typedef _SystemD = int Function(Pointer<Void>, int);
typedef _PrivacyScreenC = Int32 Function(Pointer<Void>, Int32, Int32);
typedef _PrivacyScreenD = int Function(Pointer<Void>, int, int);
typedef _ScheduleC = Int32 Function(Pointer<Void>, Uint32, Uint32);
typedef _ScheduleD = int Function(Pointer<Void>, int, int);
typedef _DrawCtlC = Int32 Function(Pointer<Void>, Int32);
typedef _DrawCtlD = int Function(Pointer<Void>, int);
typedef _DrawClearC = Int32 Function(Pointer<Void>);
typedef _DrawClearD = int Function(Pointer<Void>);
typedef _DrawStrokeC =
    Int32 Function(Pointer<Void>, Uint32, Uint32, Float, Float);
typedef _DrawStrokeD = int Function(Pointer<Void>, int, int, double, double);
typedef _QualityC = Int32 Function(Pointer<Void>, Uint32, Uint32);
typedef _QualityD = int Function(Pointer<Void>, int, int);
typedef _SetCodecC = Int32 Function(Pointer<Void>, Pointer<Utf8>);
typedef _SetCodecD = int Function(Pointer<Void>, Pointer<Utf8>);
typedef _DisplayC = Int32 Function(Pointer<Void>, Uint32);
typedef _DisplayD = int Function(Pointer<Void>, int);
typedef _VirtualDisplayC =
    Int32 Function(Pointer<Void>, Int32, Uint32, Uint32, Uint32);
typedef _VirtualDisplayD =
    int Function(Pointer<Void>, int, int, int, int);
typedef _ClipboardC = Int32 Function(Pointer<Void>, Pointer<Utf8>);
typedef _ClipboardD = int Function(Pointer<Void>, Pointer<Utf8>);
typedef _AudioReadC = Int32 Function(Pointer<Void>, Pointer<Int16>, IntPtr);
typedef _AudioReadD = int Function(Pointer<Void>, Pointer<Int16>, int);
typedef _AudioCtlC = Int32 Function(Pointer<Void>, Int32);
typedef _AudioCtlD = int Function(Pointer<Void>, int);
typedef _RecordingStartC = Int32 Function(Pointer<Void>, Pointer<Utf8>);
typedef _RecordingStartD = int Function(Pointer<Void>, Pointer<Utf8>);
typedef _RecordingStopC = Int32 Function(Pointer<Void>);
typedef _RecordingStopD = int Function(Pointer<Void>);
typedef _FileListC = Int32 Function(Pointer<Void>, Pointer<Utf8>);
typedef _FileListD = int Function(Pointer<Void>, Pointer<Utf8>);
typedef _FileReadC =
    Int32 Function(Pointer<Void>, Pointer<Utf8>, Uint64, Uint32);
typedef _FileReadD = int Function(Pointer<Void>, Pointer<Utf8>, int, int);
typedef _FileWriteC =
    Int32 Function(
      Pointer<Void>,
      Pointer<Utf8>,
      Uint64,
      Pointer<Uint8>,
      IntPtr,
      Int32,
    );
typedef _FileWriteD =
    int Function(Pointer<Void>, Pointer<Utf8>, int, Pointer<Uint8>, int, int);
typedef _FileTakeC = Int32 Function(Pointer<Void>, Pointer<Uint8>, IntPtr);
typedef _FileTakeD = int Function(Pointer<Void>, Pointer<Uint8>, int);
typedef _TermOpenC =
    Int32 Function(Pointer<Void>, Uint32, Uint32, Uint32, Pointer<Utf8>);
typedef _TermOpenD =
    int Function(Pointer<Void>, int, int, int, Pointer<Utf8>);
typedef _TermInputC =
    Int32 Function(Pointer<Void>, Uint32, Pointer<Uint8>, IntPtr);
typedef _TermInputD = int Function(Pointer<Void>, int, Pointer<Uint8>, int);
typedef _TermResizeC = Int32 Function(Pointer<Void>, Uint32, Uint32, Uint32);
typedef _TermResizeD = int Function(Pointer<Void>, int, int, int);
typedef _TermCloseC = Int32 Function(Pointer<Void>, Uint32);
typedef _TermCloseD = int Function(Pointer<Void>, int);
typedef _TermPollC =
    Int32 Function(Pointer<Void>, Uint32, Pointer<Uint8>, IntPtr);
typedef _TermPollD = int Function(Pointer<Void>, int, Pointer<Uint8>, int);
typedef _TermStatusC = Int32 Function(Pointer<Void>, Pointer<Utf8>, IntPtr);
typedef _TermStatusD = int Function(Pointer<Void>, Pointer<Utf8>, int);
typedef _HotkeyStartC = Int32 Function();
typedef _HotkeyStartD = int Function();
typedef _HotkeyPollC = Int32 Function(Pointer<Int32>, Int32);
typedef _HotkeyPollD = int Function(Pointer<Int32>, int);

/// Thin FFI wrapper around the Rust controller (`planetdesk_client.dll`).
class NativeSession {
  /// Signaling relay for the account device list and sessions. Both
  /// peers must use the same value; builds pass it with
  /// `--dart-define=PD_RELAY=relay.example.com:47821`. Empty leaves internet
  /// access off.
  static const String relayAddress = kRelayAddress;

  NativeSession._(this._lib);

  final DynamicLibrary _lib;
  Pointer<Void> _handle = nullptr;
  Timer? _timer;
  Timer? _authTimer;
  bool _assisting = false;
  bool _busy = false;

  final ValueNotifier<ui.Image?> image = ValueNotifier(null);
  final ValueNotifier<Map<String, dynamic>> stats = ValueNotifier(
    const <String, dynamic>{},
  );

  /// Repeat-use buffers for the frame poll. A 1080p frame is 8 MiB, and a
  /// fresh `calloc` for it (which also zeroes it) plus a second `Uint8List`
  /// copy cost ~4 ms per frame in a profile build. The decoder overwrites
  /// every byte, so one buffer reused across ticks is enough; it is freed when
  /// the session disconnects.
  Pointer<Uint8> _frameBuf = nullptr;
  int _frameBufSize = 0;
  final Pointer<Uint32> _frameW = calloc<Uint32>();
  final Pointer<Uint32> _frameH = calloc<Uint32>();
  final Pointer<Uint64> _frameSeq = calloc<Uint64>();

  Pointer<Uint8> _frameBuffer(int size) {
    if (_frameBufSize >= size) return _frameBuf;
    if (_frameBuf != nullptr) calloc.free(_frameBuf);
    _frameBuf = calloc<Uint8>(size);
    _frameBufSize = size;
    return _frameBuf;
  }

  void _freeFrameBuffers() {
    if (_frameBuf != nullptr) {
      calloc.free(_frameBuf);
      _frameBuf = nullptr;
      _frameBufSize = 0;
    }
  }

  static DynamicLibrary _open() {
    return openNativeLibrary();
  }

  factory NativeSession.create() => NativeSession._(_open());

  /// Cache for the process-wide hotkey hook, which is not tied to a session.
  static DynamicLibrary? _hotkeyLib;
  static bool _hotkeysActive = false;

  static DynamicLibrary? _hotkeyLibrary() {
    if (kIsWeb) return null;
    try {
      return _hotkeyLib ??= _open();
    } catch (e) {
      debugPrint('hotkey hook library unavailable: $e');
      return null;
    }
  }

  /// Starts the Windows low-level keyboard hook that captures Win and Alt+Tab
  /// while this app is in the foreground. No-op on platforms without it and
  /// when the loaded client predates the hook, so input keeps working.
  static void startDesktopHotkeys() {
    if (_hotkeysActive) return;
    final lib = _hotkeyLibrary();
    if (lib == null) return;
    try {
      final start = lib.lookupFunction<_HotkeyStartC, _HotkeyStartD>(
        'pd_hotkey_start',
      );
      _hotkeysActive = start() == 1;
    } catch (e) {
      debugPrint('desktop hotkey hook unavailable: $e');
    }
  }

  static void stopDesktopHotkeys() {
    if (!_hotkeysActive) return;
    _hotkeysActive = false;
    try {
      _hotkeyLibrary()
          ?.lookupFunction<_HotkeyStartC, _HotkeyStartD>('pd_hotkey_stop')();
    } catch (e) {
      debugPrint('desktop hotkey hook stop failed: $e');
    }
  }

  /// Captured key transitions from the hook, packed as
  /// `(scancode << 1) | (down ? 1 : 0)`. Empty when nothing was captured.
  static List<int> pollDesktopHotkeys({int maxEvents = 32}) {
    if (!_hotkeysActive) return const [];
    final lib = _hotkeyLibrary();
    if (lib == null) return const [];
    final buf = malloc<Int32>(maxEvents);
    try {
      final poll = lib.lookupFunction<_HotkeyPollC, _HotkeyPollD>(
        'pd_hotkey_poll',
      );
      final n = poll(buf, maxEvents);
      if (n <= 0) return const [];
      return List<int>.generate(n, (i) => buf[i]);
    } catch (e) {
      debugPrint('desktop hotkey poll failed: $e');
      return const [];
    } finally {
      malloc.free(buf);
    }
  }

  int get _frameSize =>
      _lib.lookupFunction<_SizeC, _SizeD>('pd_frame_size')(_handle);

  /// Android only: Flutter texture the Rust MediaCodec decoder renders into.
  /// Null when the native SurfaceView path is active or on other platforms.
  int? textureId;

  /// True when video is rendered by the native SurfaceView layer under Flutter
  /// instead of a Flutter texture. The session page then reports the picture
  /// rect and leaves that area transparent.
  bool surfaceViewActive = false;

  /// Size of the hardware-decoded picture, set once frames flow.
  final ValueNotifier<ui.Size?> videoSize = ValueNotifier(null);

  static const _video = MethodChannel('planetdesk/video');
  bool _closed = false;
  String? _lastError;

  /// Hands the video Surface to Rust before the session starts, so the
  /// decode thread picks hardware decode from its very first frame.
  Future<void> _attachVideo() async {
    if (defaultTargetPlatform != TargetPlatform.android || kIsWeb) return;
    try {
      final result = await _video.invokeMethod<Object?>('attach');
      if (result is Map) {
        surfaceViewActive = result['surfaceView'] == true;
        textureId = (result['textureId'] as num?)?.toInt();
      } else {
        // Older native side returned the texture id directly.
        surfaceViewActive = false;
        textureId = result as int?;
      }
    } catch (e) {
      debugPrint('video surface unavailable, using software decode: $e');
      surfaceViewActive = false;
      textureId = null;
    }
  }

  /// Positions the native video layer. [rect] is in physical pixels relative to
  /// the Flutter view.
  Future<void> setVideoRect(ui.Rect rect) async {
    if (defaultTargetPlatform != TargetPlatform.android || kIsWeb) return;
    try {
      await _video.invokeMethod<void>('setVideoRect', {
        'left': rect.left,
        'top': rect.top,
        'width': rect.width,
        'height': rect.height,
      });
    } catch (e) {
      debugPrint('video rect update failed: $e');
    }
  }

  /// Asks Android for a screen refresh rate that fits a stream of [fps].
  Future<void> matchDisplay(int fps) async {
    if (defaultTargetPlatform != TargetPlatform.android || kIsWeb) return;
    try {
      await _video.invokeMethod<void>('setFrameRate', {'fps': fps});
    } catch (e) {
      debugPrint('display rate request failed: $e');
    }
  }

  /// The screen's refresh rate right now, asked from Android because Flutter's
  /// own value can stay at what the screen ran at when the app opened. 0 when
  /// unknown.
  Future<double> screenRate() async {
    if (defaultTargetPlatform != TargetPlatform.android || kIsWeb) return 0;
    try {
      return await _video.invokeMethod<double>('screenRate') ?? 0;
    } catch (e) {
      debugPrint('screen rate check failed: $e');
      return 0;
    }
  }

  /// True when this device's hardware decoder declares it keeps up with [fps].
  Future<bool> canDecode(int width, int height, int fps) async {
    if (defaultTargetPlatform != TargetPlatform.android || kIsWeb) return false;
    try {
      return await _video.invokeMethod<bool>('canDecode', {
            'width': width,
            'height': height,
            'fps': fps,
          }) ??
          false;
    } catch (e) {
      debugPrint('decoder check failed: $e');
      return false;
    }
  }

  /// Hides the native video layer when the session view goes away.
  Future<void> hideVideo() async {
    if (defaultTargetPlatform != TargetPlatform.android || kIsWeb) return;
    try {
      await _video.invokeMethod<void>('hideVideo');
    } catch (e) {
      debugPrint('video hide failed: $e');
    }
  }

  /// What the host shows as "in control". Filled from the phone's model name.
  static String clientName = 'Android device';

  /// Optional second secret the PC asks for after the account token. Empty
  /// means "no password"; the host decides whether one is required.
  static String accessPassword = '';

  /// Asks native code for the phone's model, once, at startup.
  static Future<void> loadDeviceName() async {
    if (kIsWeb || defaultTargetPlatform != TargetPlatform.android) return;
    try {
      const channel = MethodChannel('planetdesk/device');
      final info = await channel.invokeMethod<Map<Object?, Object?>>('info');
      final model = (info?['model'] as String?)?.trim();
      if (model != null && model.isNotEmpty) clientName = model;
    } catch (e) {
      debugPrint('device name unavailable: $e');
    }
  }

  void _sendClientName() {
    if (kIsWeb) return;
    try {
      final setter = _lib
          .lookupFunction<
            Int32 Function(Pointer<Utf8>),
            int Function(Pointer<Utf8>)
          >('pd_set_client_name');
      final text = clientName.toNativeUtf8();
      try {
        setter(text);
      } finally {
        malloc.free(text);
      }
    } catch (e) {
      debugPrint('client name unavailable: $e');
    }
  }

  void _sendAccessPassword() {
    if (kIsWeb) return;
    try {
      final setter = _lib
          .lookupFunction<
            Int32 Function(Pointer<Utf8>),
            int Function(Pointer<Utf8>)
          >('pd_set_access_password');
      final text = accessPassword.toNativeUtf8();
      try {
        setter(text);
      } finally {
        malloc.free(text);
      }
    } catch (e) {
      debugPrint('connection password unavailable: $e');
    }
  }

  /// Hands the host device ID and one-time code to native code, or clears both
  /// for an ordinary session. Native keeps them in a separate slot from the
  /// account token, so a normal connect can never inherit an old code.
  void _sendAssist(String deviceId, String code) {
    if (kIsWeb) return;
    try {
      final setter = _lib
          .lookupFunction<
            Int32 Function(Pointer<Utf8>, Pointer<Utf8>),
            int Function(Pointer<Utf8>, Pointer<Utf8>)
          >('pd_set_assist');
      final id = deviceId.toNativeUtf8();
      final secret = code.toNativeUtf8();
      try {
        setter(id, secret);
      } finally {
        malloc.free(id);
        malloc.free(secret);
      }
    } catch (e) {
      debugPrint('assistance credentials unavailable: $e');
    }
  }

  /// Hands the relay address to native code. Empty clears it, so a stale build
  /// value cannot keep a rendezvous alive after the app was configured without
  /// a relay.
  void _sendRelay() {
    if (kIsWeb) return;
    try {
      final setter = _lib
          .lookupFunction<
            Int32 Function(Pointer<Utf8>),
            int Function(Pointer<Utf8>)
          >('pd_set_relay');
      final text = relayAddress.toNativeUtf8();
      try {
        setter(text);
      } finally {
        malloc.free(text);
      }
    } catch (e) {
      debugPrint('relay address unavailable: $e');
    }
  }

  /// Hands the host's LAN certificate fingerprint to native code.
  ///
  /// The controller only dials [Device.address] when it can pin the peer, so a
  /// missing or empty value clears any pin left from the previous session and
  /// the native side takes the relay instead of trusting any certificate.
  void _sendLanPin(String? hash) {
    if (kIsWeb) return;
    try {
      final setter = _lib
          .lookupFunction<
            Int32 Function(Pointer<Utf8>),
            int Function(Pointer<Utf8>)
          >('pd_set_lan_pin');
      final text = (hash ?? '').toNativeUtf8();
      try {
        setter(text);
      } finally {
        malloc.free(text);
      }
    } catch (e) {
      debugPrint('LAN certificate pin unavailable: $e');
    }
  }

  /// Hands the account token to native code; the host refuses a controller
  /// that cannot prove it is on the same account. Returns the token so the
  /// WebRTC fallback can reuse it instead of refreshing twice.
  Future<String?> _sendAuthToken() async {
    if (kIsWeb) return null;
    String? token;
    try {
      token = await Account.instance.idToken();
    } catch (e) {
      debugPrint('account token unavailable: $e');
    }
    // Keep the last good token when a refresh fails offline: the native
    // reconnect loop will keep trying until a new one can be fetched.
    if (token != null && token.isNotEmpty) {
      try {
        final setter = _lib
            .lookupFunction<
              Int32 Function(Pointer<Utf8>),
              int Function(Pointer<Utf8>)
            >('pd_set_auth_token');
        final text = token.toNativeUtf8();
        try {
          setter(text);
        } finally {
          malloc.free(text);
        }
      } catch (e) {
        debugPrint('auth token not sent: $e');
      }
    }
    return token;
  }

  /// Connects to [address].
  ///
  /// The direct QUIC path always goes first, so a host on the same Wi-Fi
  /// connects exactly as before. When the account is signed in and [deviceId]
  /// is the host's relay id, the native client falls back to the
  /// relay-signaled WebRTC channel for a PC on another network.
  ///
  /// [assistDeviceId] and [assistCode] come from the host's assistance card.
  /// They are sent in the Hello and replace the account token for that one
  /// session; passing neither clears any previously set pair.
  Future<void> connect(
    String address, {
    String? deviceId,
    String? lanCertHash,
    String? assistDeviceId,
    String? assistCode,
  }) async {
    await _attachVideo();
    _sendClientName();
    final assisting =
        !kIsWeb &&
        assistDeviceId != null &&
        assistDeviceId.trim().isNotEmpty &&
        assistCode != null &&
        assistCode.trim().isNotEmpty;
    _sendAssist(
      assisting ? assistDeviceId : '',
      assisting ? assistCode : '',
    );
    _sendRelay();
    _sendAccessPassword();
    // Before the dial: the controller refuses a direct connection it cannot
    // authenticate, and this is the only thing that makes the LAN path work.
    _sendLanPin(lanCertHash);
    // Assistance is the credential, and it has to work on a PC with no account
    // at all: skip the token refresh instead of waiting on a network round trip
    // that the session will not use.
    final token = assisting ? null : await _sendAuthToken();
    if (_closed) return;
    // The host refuses a controller without a credential, and only says so in
    // its own log. Tell the user here instead of spinning forever. An armed
    // assistance code is the credential, so it does not need an account.
    if (!assisting && !kIsWeb && (token == null || token.isEmpty)) {
      stats.value = {
        'error':
            Account.instance.error ??
            'Sign in required: sign in with the same account as this PC.',
        'sign_in_required': true,
      };
      return;
    }
    if (_handle != nullptr) disconnect();
    _assisting = assisting;
    final addr = address.toNativeUtf8();
    try {
      final uid = Account.instance.session?.uid ?? '';
      _handle = assisting
          ? _lib.lookupFunction<_StartC, _StartD>('pd_start')(addr)
          : _dial(addr, uid, deviceId ?? '', token ?? '');
    } finally {
      malloc.free(addr);
    }
    _timer ??= Timer.periodic(const Duration(milliseconds: 33), (_) => _tick());
    _authTimer?.cancel();
    if (!assisting && !kIsWeb) {
      // Firebase ID tokens last about an hour. Keep the native side on a
      // fresh one so a reconnect after a network change never presents an
      // expired token to the relay or the host.
      _authTimer = Timer.periodic(const Duration(minutes: 5), (_) {
        if (_closed || _handle == nullptr) return;
        unawaited(_sendAuthToken());
      });
    }
  }

  /// Pushes the newest account token to native code, e.g. after the app
  /// returns from the background where timers were paused.
  Future<void> refreshAuthToken() async {
    if (_closed || _handle == nullptr || _assisting || kIsWeb) return;
    await _sendAuthToken();
  }

  /// Starts a session that may fall back to the relay, degrading to a direct
  /// start when the loaded library predates the dial ABI (a stale build).
  ///
  /// The Rust side ignores an empty uid, device id or token and keeps the
  /// direct path only.
  Pointer<Void> _dial(
    Pointer<Utf8> addr,
    String uid,
    String deviceId,
    String token,
  ) {
    final uidText = uid.toNativeUtf8();
    final deviceText = deviceId.toNativeUtf8();
    final tokenText = token.toNativeUtf8();
    try {
      final dial = _lib.lookupFunction<_DialC, _DialD>('pd_device_dial');
      return dial(addr, uidText, deviceText, tokenText);
    } catch (e) {
      debugPrint('pd_device_dial unavailable, trying pd_start_remote: $e');
    } finally {
      malloc.free(uidText);
      malloc.free(deviceText);
      malloc.free(tokenText);
    }

    final _StartRemoteD legacy;
    try {
      legacy = _lib.lookupFunction<_StartRemoteC, _StartRemoteD>(
        'pd_start_remote',
      );
    } catch (e) {
      debugPrint('pd_start_remote unavailable, connecting directly: $e');
      return _lib.lookupFunction<_StartC, _StartD>('pd_start')(addr);
    }
    final empty = ''.toNativeUtf8();
    final legacyUid = uid.toNativeUtf8();
    final legacyDevice = deviceId.toNativeUtf8();
    final legacyToken = token.toNativeUtf8();
    try {
      return legacy(addr, empty, legacyUid, legacyDevice, legacyToken);
    } finally {
      malloc.free(empty);
      malloc.free(legacyUid);
      malloc.free(legacyDevice);
      malloc.free(legacyToken);
    }
  }

  void disconnect() {
    _timer?.cancel();
    _timer = null;
    _authTimer?.cancel();
    _authTimer = null;
    _assisting = false;
    // The buffers are idle here: [_tick] is guarded by `_busy` and the timer is
    // gone, so nothing can be reading them while they are released.
    _freeFrameBuffers();
    if (_handle != nullptr) {
      _lib.lookupFunction<_StopC, _StopD>('pd_stop')(_handle);
      _handle = nullptr;
    }
    final previous = image.value;
    image.value = null;
    // Clear it first so no widget keeps painting a disposed frame.
    previous?.dispose();
  }

  Future<void> _tick() async {
    if (_handle == nullptr || _busy) return;
    _busy = true;
    try {
      _readStats();
      final size = _frameSize;
      if (size == 0) return;
      final w = _frameW;
      final h = _frameH;
      final seq = _frameSeq;
      final buf = _frameBuffer(size);
      final poll = _lib.lookupFunction<_PollC, _PollD>('pd_poll_frame');
      final ok = poll(_handle, buf, size, w, h, seq);
      if (ok != 1) return;
      // The reusable buffer is only valid until the next tick, and
      // [decodeImageFromPixels] copies the pixels on a background thread, so
      // the decoder still gets its own frame-sized copy.
      final bytes = Uint8List.fromList(buf.asTypedList(size));
      final next = await _toImage(bytes, w.value, h.value);
      if (_closed) {
        next.dispose();
        return;
      }
      final previous = image.value;
      image.value = next;
      // Dispose the old frame only after the new one is in place: a widget
      // may still be painting it until the notification rebuilds.
      previous?.dispose();
    } catch (e) {
      debugPrint('native tick failed: $e');
    } finally {
      _busy = false;
    }
  }

  Future<ui.Image> _toImage(Uint8List rgba, int width, int height) {
    final completer = Completer<ui.Image>();
    ui.decodeImageFromPixels(
      rgba,
      width,
      height,
      ui.PixelFormat.rgba8888,
      completer.complete,
    );
    return completer.future;
  }

  /// Moves the remote cursor. Coordinates are normalized to the captured screen.
  void pointer(double x, double y, {int buttons = 0}) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_PointerC, _PointerD>('pd_pointer')(
      _handle,
      x.clamp(0.0, 1.0),
      y.clamp(0.0, 1.0),
      buttons,
    );
  }

  /// Moves the remote cursor by a relative delta in mouse units, for game
  /// pointer-lock. Unlike [pointer], the host injects a bare move, so an FPS
  /// camera turns instead of the cursor snapping to a normalized position.
  void pointerRelative(double dx, double dy, {int buttons = 0}) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_PointerRelC, _PointerRelD>('pd_pointer_relative')(
      _handle,
      dx.round(),
      dy.round(),
      buttons,
    );
  }

  void key(int scancode, {required bool down}) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_KeyC, _KeyD>('pd_key')(
      _handle,
      scancode,
      down ? 1 : 0,
      0,
    );
  }

  /// Forwards one physical gamepad snapshot. The buttons mask already uses the
  /// XInput layout; triggers are 0..255 and sticks -32768..32767.
  void gamepad(
    int index,
    int buttons,
    int leftTrigger,
    int rightTrigger,
    int thumbLx,
    int thumbLy,
    int thumbRx,
    int thumbRy,
  ) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_GamepadC, _GamepadD>('pd_gamepad')(
      _handle,
      index,
      buttons,
      leftTrigger,
      rightTrigger,
      thumbLx,
      thumbLy,
      thumbRx,
      thumbRy,
    );
  }

  void scroll(int dy) => scrollBy(0, dy);

  Pointer<Int16> _micBuf = nullptr;
  int _micBufLen = 0;

  /// Sends 48 kHz mono microphone PCM; an empty list stops the host mic.
  void micAudio(Int16List pcm) {
    if (_handle == nullptr) return;
    final send = _lib.lookupFunction<_MicC, _MicD>('pd_mic_audio');
    if (pcm.isEmpty) {
      send(_handle, nullptr, 0);
      return;
    }
    if (_micBufLen < pcm.length) {
      if (_micBuf != nullptr) calloc.free(_micBuf);
      _micBuf = calloc<Int16>(pcm.length);
      _micBufLen = pcm.length;
    }
    _micBuf.asTypedList(pcm.length).setAll(0, pcm);
    send(_handle, _micBuf, pcm.length);
  }

  /// One wheel notch on either axis. Positive scrolls down/right.
  void scrollBy(int dx, int dy) {
    if (_handle == nullptr || (dx == 0 && dy == 0)) return;
    _lib.lookupFunction<_ScrollC, _ScrollD>('pd_scroll')(_handle, dx, dy);
  }

  /// System actions, mirroring the protocol enum values.
  void system(SystemAction action) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_SystemC, _SystemD>('pd_system')(_handle, action.code);
  }

  /// Arms the host power timer. `minutes == 0` cancels it; `action` is
  /// 0 shutdown, 1 restart, 2 sleep. The host keeps the timer running even if
  /// this controller disconnects.
  void shutdownSchedule({required int minutes, required int action}) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_ScheduleC, _ScheduleD>('pd_shutdown_schedule')(
      _handle,
      minutes,
      action,
    );
  }

  /// Lists a directory on the host; an empty path lists the drives.
  void fileList(String path) {
    if (_handle == nullptr) return;
    final ptr = path.toNativeUtf8();
    try {
      _lib.lookupFunction<_FileListC, _FileListD>('pd_file_list')(_handle, ptr);
    } finally {
      calloc.free(ptr);
    }
  }

  /// Pulls one chunk of a host file.
  void fileRead(String path, int offset, int length) {
    if (_handle == nullptr) return;
    final ptr = path.toNativeUtf8();
    try {
      _lib.lookupFunction<_FileReadC, _FileReadD>('pd_file_read')(
        _handle,
        ptr,
        offset,
        length,
      );
    } finally {
      calloc.free(ptr);
    }
  }

  /// Pushes one slice of a local file to the host.
  void fileWrite(
    String path,
    int offset,
    Uint8List data, {
    bool truncate = false,
  }) {
    if (_handle == nullptr) return;
    final ptr = path.toNativeUtf8();
    final buf = calloc<Uint8>(data.isEmpty ? 1 : data.length);
    try {
      if (data.isNotEmpty) buf.asTypedList(data.length).setAll(0, data);
      _lib.lookupFunction<_FileWriteC, _FileWriteD>('pd_file_write')(
        _handle,
        ptr,
        offset,
        buf,
        data.length,
        truncate ? 1 : 0,
      );
    } finally {
      calloc.free(ptr);
      calloc.free(buf);
    }
  }

  /// Copies the newest downloaded chunk payload into [out].
  int fileTake(Uint8List out) {
    if (_handle == nullptr || out.isEmpty) return 0;
    final buf = calloc<Uint8>(out.length);
    try {
      final n = _lib.lookupFunction<_FileTakeC, _FileTakeD>('pd_file_take')(
        _handle,
        buf,
        out.length,
      );
      if (n > 0) out.setRange(0, n, buf.asTypedList(n));
      return n;
    } finally {
      calloc.free(buf);
    }
  }

  /// Blanks or restores the physical screen on the host. [blockInput] also
  /// blocks the PC's local keyboard and mouse while the screen is blanked.
  void setPrivacyScreen(bool enabled, {bool blockInput = false}) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_PrivacyScreenC, _PrivacyScreenD>('pd_privacy_screen')(
      _handle,
      enabled ? 1 : 0,
      blockInput ? 1 : 0,
    );
  }

  /// Hides or shows the PC pointer in the streamed picture.
  void setCursorHidden(bool hidden) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_SystemC, _SystemD>('pd_cursor_hidden')(
      _handle,
      hidden ? 1 : 0,
    );
  }

  /// Turns the host annotation overlay on or off.
  void setDrawEnabled(bool enabled) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_DrawCtlC, _DrawCtlD>('pd_set_draw_enabled')(
      _handle,
      enabled ? 1 : 0,
    );
  }

  /// Sends one point of an annotation stroke: phase 1 start, 2 move, 3 end,
  /// with [x]/[y] normalized 0..1 of the host monitor.
  void drawStroke(int id, int phase, double x, double y) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_DrawStrokeC, _DrawStrokeD>('pd_draw_stroke')(
      _handle,
      id,
      phase,
      x.clamp(0.0, 1.0),
      y.clamp(0.0, 1.0),
    );
  }

  /// Clears every annotation on the host.
  void clearDraw() {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_DrawClearC, _DrawClearD>('pd_clear_draw')(_handle);
  }

  /// Applies a new capture configuration on the host (fps and bitrate).
  void setQuality({required int fps, required int bitrateKbps}) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_QualityC, _QualityD>('pd_set_quality')(
      _handle,
      fps,
      bitrateKbps,
    );
  }

  /// Switches the host encoder. The host restarts capture and streams a fresh
  /// keyframe, so call this only when the codec actually changed.
  void setCodec(String codec) {
    if (_handle == nullptr) return;
    final value = codec.toNativeUtf8();
    try {
      _lib.lookupFunction<_SetCodecC, _SetCodecD>('pd_set_codec')(
        _handle,
        value,
      );
    } finally {
      malloc.free(value);
    }
  }

  /// Newest host directory listing as JSON. It has its own call because a
  /// folder with a few hundred files does not fit in the status blob, and a
  /// status that does not fit is dropped whole.
  String listingJson() {
    if (_handle == nullptr) return '';
    final length = _lib
        .lookupFunction<
          Int32 Function(Pointer<Void>),
          int Function(Pointer<Void>)
        >('pd_file_listing_len');
    final read = _lib
        .lookupFunction<
          Int32 Function(Pointer<Void>, Pointer<Utf8>, IntPtr),
          int Function(Pointer<Void>, Pointer<Utf8>, int)
        >('pd_file_listing');
    final need = length(_handle);
    if (need <= 0) return '';
    final buf = malloc<Uint8>(need + 1);
    try {
      final written = read(_handle, buf.cast<Utf8>(), need + 1);
      if (written <= 0) return '';
      return utf8.decode(buf.asTypedList(written));
    } finally {
      malloc.free(buf);
    }
  }

  /// Switches the monitor the host streams (index from `stats['displays']`).
  void selectDisplay(int index) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_DisplayC, _DisplayD>('pd_select_display')(
      _handle,
      index,
    );
  }

  /// Asks the PC for its windows; `stats['window_lists']` counts the replies.
  /// Only call when `stats['window_supported']` is true, which an older native
  /// library never reports.
  void refreshWindows() {
    if (_handle == nullptr) return;
    _lib.lookupFunction<
      Int32 Function(Pointer<Void>),
      int Function(Pointer<Void>)
    >('pd_list_windows')(_handle);
  }

  /// Streams one window (id from [windows]), 0 for the whole screen.
  void selectWindow(int id) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_DisplayC, _DisplayD>('pd_select_window')(_handle, id);
  }

  /// Newest window list from the PC, front to back.
  List<Map<String, dynamic>> windows() {
    if (_handle == nullptr) return const [];
    final length = _lib
        .lookupFunction<
          Int32 Function(Pointer<Void>),
          int Function(Pointer<Void>)
        >('pd_window_list_len');
    final read = _lib
        .lookupFunction<
          Int32 Function(Pointer<Void>, Pointer<Utf8>, IntPtr),
          int Function(Pointer<Void>, Pointer<Utf8>, int)
        >('pd_window_list');
    final need = length(_handle);
    if (need <= 0) return const [];
    final buf = malloc<Uint8>(need);
    try {
      // A list that grew in between is skipped; the next reply reads it.
      final written = read(_handle, buf.cast<Utf8>(), need);
      if (written <= 0) return const [];
      final list = jsonDecode(utf8.decode(buf.asTypedList(written))) as List;
      return list.cast<Map<String, dynamic>>();
    } catch (e) {
      debugPrint('PD window list parse failed: $e');
      return const [];
    } finally {
      malloc.free(buf);
    }
  }

  /// Asks the host to create (or remove) a virtual monitor at the controller's
  /// native resolution and refresh rate. Free feature; needs the host driver.
  void setVirtualDisplay({
    required bool enabled,
    required int width,
    required int height,
    required int refreshHz,
  }) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_VirtualDisplayC, _VirtualDisplayD>(
      'pd_virtual_display',
    )(_handle, enabled ? 1 : 0, width, height, refreshHz);
  }

  /// Pushes local clipboard text to the host machine.
  void setClipboard(String text) {
    if (_handle == nullptr) return;
    final ptr = text.toNativeUtf8();
    try {
      _lib.lookupFunction<_ClipboardC, _ClipboardD>('pd_clipboard_set')(
        _handle,
        ptr,
      );
    } finally {
      calloc.free(ptr);
    }
  }

  /// Pushes a PNG image to the host machine's clipboard.
  void setClipboardImage(Uint8List png) {
    if (_handle == nullptr) return;
    final buf = malloc<Uint8>(png.isEmpty ? 1 : png.length);
    try {
      if (png.isNotEmpty) buf.asTypedList(png.length).setAll(0, png);
      _lib.lookupFunction<
        Int32 Function(Pointer<Void>, Pointer<Uint8>, IntPtr),
        int Function(Pointer<Void>, Pointer<Uint8>, int)
      >('pd_clipboard_image_set')(_handle, buf, png.length);
    } finally {
      malloc.free(buf);
    }
  }

  /// Newest PNG the host clipboard holds, or null when it holds no image.
  Uint8List? clipboardImage() {
    if (_handle == nullptr) return null;
    final length =
        _lib.lookupFunction<Int32 Function(Pointer<Void>), int Function(Pointer<Void>)>(
          'pd_clipboard_image_len',
        );
    final read =
        _lib.lookupFunction<
          Int32 Function(Pointer<Void>, Pointer<Uint8>, IntPtr),
          int Function(Pointer<Void>, Pointer<Uint8>, int)
        >('pd_clipboard_image');
    final need = length(_handle);
    if (need <= 0) return null;
    final buf = malloc<Uint8>(need);
    try {
      final written = read(_handle, buf, need);
      if (written <= 0) return null;
      return Uint8List.fromList(buf.asTypedList(written));
    } finally {
      malloc.free(buf);
    }
  }

  /// Files the host clipboard advertises, as JSON.
  String clipboardFilesJson() {
    if (_handle == nullptr) return '[]';
    final length =
        _lib.lookupFunction<Int32 Function(Pointer<Void>), int Function(Pointer<Void>)>(
          'pd_clipboard_files_len',
        );
    final read =
        _lib.lookupFunction<
          Int32 Function(Pointer<Void>, Pointer<Utf8>, IntPtr),
          int Function(Pointer<Void>, Pointer<Utf8>, int)
        >('pd_clipboard_files');
    final need = length(_handle);
    if (need <= 0) return '[]';
    final buf = malloc<Uint8>(need + 1);
    try {
      final written = read(_handle, buf.cast<Utf8>(), need + 1);
      if (written <= 0) return '[]';
      return utf8.decode(buf.asTypedList(written));
    } finally {
      malloc.free(buf);
    }
  }

  /// Puts already-uploaded host [paths] on the host clipboard as a file list.
  void setClipboardFiles(List<String> paths) {
    if (_handle == nullptr) return;
    final ptr = jsonEncode(paths).toNativeUtf8();
    try {
      _lib.lookupFunction<_ClipboardC, _ClipboardD>('pd_clipboard_files_set')(
        _handle,
        ptr,
      );
    } finally {
      malloc.free(ptr);
    }
  }

  /// Copies the newest host audio chunk into [out].
  ///
  /// Returns the number of interleaved samples written, 0 when nothing has
  /// arrived yet, or -1 when [out] is smaller than the chunk.
  int readAudio(Int16List out) {
    if (_handle == nullptr) return 0;
    final read = _lib.lookupFunction<_AudioReadC, _AudioReadD>('pd_audio_read');
    final buf = calloc<Int16>(out.length);
    try {
      final n = read(_handle, buf, out.length);
      if (n <= 0) return n;
      out.setRange(0, n, buf.asTypedList(n));
      return n;
    } finally {
      calloc.free(buf);
    }
  }

  /// Turns host system-audio streaming on or off.
  void setAudioEnabled(bool enabled) {
    if (_handle == nullptr) return;
    _lib.lookupFunction<_AudioCtlC, _AudioCtlD>('pd_audio_control')(
      _handle,
      enabled ? 1 : 0,
    );
  }

  /// Starts muxing the incoming session stream to [path] as MP4.
  bool startRecording(String path) {
    if (_handle == nullptr) return false;
    final ptr = path.toNativeUtf8();
    try {
      final start =
          _lib.lookupFunction<_RecordingStartC, _RecordingStartD>(
            'pd_recording_start',
          );
      return start(_handle, ptr) == 1;
    } finally {
      malloc.free(ptr);
    }
  }

  /// Stops recording and finalizes the MP4: 1 saved, 0 nothing running, -1 error.
  int stopRecording() {
    if (_handle == nullptr) return -1;
    final stop = _lib.lookupFunction<_RecordingStopC, _RecordingStopD>(
      'pd_recording_stop',
    );
    return stop(_handle);
  }

  /// Reads the native status immediately instead of waiting for the next tick.
  void refreshStats() {
    if (_handle != nullptr) _readStats();
  }

  /// Asks the host's controller to hand over input control (view-only mode).
  bool requestControl() {
    if (_handle == nullptr) return false;
    return _lib
            .lookupFunction<_ControlRequestC, _ControlRequestD>(
              'pd_request_control',
            )(_handle) ==
        1;
  }

  /// Accepts or declines a viewer's handover request. 0 targets the request
  /// currently shown in [stats].
  bool respondControl(int requestId, {required bool accept}) {
    if (_handle == nullptr) return false;
    return _lib
            .lookupFunction<_ControlRespondC, _ControlRespondD>(
              'pd_respond_control',
            )(_handle, requestId, accept ? 1 : 0) ==
        1;
  }

  /// Dismisses the last control result message.
  void clearControlMessage() {
    if (_handle == nullptr) return;
    _lib
        .lookupFunction<_ControlRequestC, _ControlRequestD>(
          'pd_clear_control_message',
        )(_handle);
  }

  void _readStats() {
    final buf = calloc<Uint8>(8192);
    try {
      final read = _lib.lookupFunction<_StatusC, _StatusD>('pd_status');
      final n = read(_handle, buf.cast<Utf8>(), 8192);
      if (n <= 0) return;
      final json = utf8.decode(buf.asTypedList(n));
      final map = jsonDecode(json) as Map<String, dynamic>;
      final err = map['error'];
      if (err != _lastError) {
        _lastError = err as String?;
        debugPrint(
          'PD session status: connected=${map['connected']} decoder=${map['decoder']} error=$err',
        );
      }
      stats.value = map;
      if (map['hw_decode'] == true) {
        final w = (map['video_w'] as num?)?.toDouble() ?? 0;
        final h = (map['video_h'] as num?)?.toDouble() ?? 0;
        final frames = (map['frames'] as num?)?.toInt() ?? 0;
        if (w > 0 && h > 0 && frames > 0) {
          final next = ui.Size(w, h);
          if (videoSize.value != next) videoSize.value = next;
        }
      }
    } catch (e) {
      // Status is best-effort, but say why it failed.
      debugPrint('PD status parse failed: $e');
    } finally {
      calloc.free(buf);
    }
  }

  // --- Remote terminal -----------------------------------------------------

  /// Opens a shell on the host. Up to five may be open at once.
  bool terminalOpen(int id, {int cols = 100, int rows = 30, String shell = 'cmd'}) {
    if (_handle == nullptr) return false;
    final shellPtr = shell.toNativeUtf8();
    try {
      final open =
          _lib.lookupFunction<_TermOpenC, _TermOpenD>('pd_terminal_open');
      return open(_handle, id, cols, rows, shellPtr) == 1;
    } finally {
      malloc.free(shellPtr);
    }
  }

  /// Sends raw bytes (typed text or control characters) to a shell.
  bool terminalInput(int id, List<int> data) {
    if (_handle == nullptr) return false;
    final buf = malloc<Uint8>(data.isEmpty ? 1 : data.length);
    try {
      buf.asTypedList(data.length).setAll(0, data);
      final input =
          _lib.lookupFunction<_TermInputC, _TermInputD>('pd_terminal_input');
      return input(_handle, id, buf, data.length) == 1;
    } finally {
      malloc.free(buf);
    }
  }

  /// Tells the host how many columns and rows the view can show.
  bool terminalResize(int id, int cols, int rows) {
    if (_handle == nullptr) return false;
    final resize =
        _lib.lookupFunction<_TermResizeC, _TermResizeD>('pd_terminal_resize');
    return resize(_handle, id, cols, rows) == 1;
  }

  /// Closes a shell. The final output stays readable in the view.
  bool terminalClose(int id) {
    if (_handle == nullptr) return false;
    final close =
        _lib.lookupFunction<_TermCloseC, _TermCloseD>('pd_terminal_close');
    return close(_handle, id) == 1;
  }

  /// Drains pending output into [out]; returns how many bytes were written.
  int terminalPoll(int id, Uint8List out) {
    if (_handle == nullptr) return 0;
    final buf = malloc<Uint8>(out.isEmpty ? 1 : out.length);
    try {
      final poll =
          _lib.lookupFunction<_TermPollC, _TermPollD>('pd_terminal_poll');
      final n = poll(_handle, id, buf, out.length);
      if (n > 0) out.setRange(0, n, buf.asTypedList(n));
      return n;
    } finally {
      malloc.free(buf);
    }
  }

  /// Tab state (open/closed/exit code/pending bytes) as decoded JSON.
  Map<String, dynamic>? terminalStatus() {
    if (_handle == nullptr) return null;
    final buf = calloc<Uint8>(8192);
    try {
      final status =
          _lib.lookupFunction<_TermStatusC, _TermStatusD>('pd_terminal_status');
      final n = status(_handle, buf.cast<Utf8>(), 8192);
      if (n <= 0) return null;
      return jsonDecode(utf8.decode(buf.asTypedList(n)))
          as Map<String, dynamic>;
    } catch (e) {
      debugPrint('PD terminal status parse failed: $e');
      return null;
    } finally {
      calloc.free(buf);
    }
  }

  void dispose() {
    _closed = true;
    disconnect();
    _freeFrameBuffers();
    calloc.free(_frameW);
    calloc.free(_frameH);
    calloc.free(_frameSeq);
    image.dispose();
    videoSize.dispose();
    stats.dispose();
  }
}
