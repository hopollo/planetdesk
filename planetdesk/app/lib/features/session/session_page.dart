import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/foundation.dart'
    show TargetPlatform, ValueListenable, defaultTargetPlatform, kIsWeb;
import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../keyboard/keyboard_sheet.dart';
import 'clipboard_banner.dart';

import '../../core/audio_sink.dart';
import '../../core/account.dart';
import '../../core/device_store.dart';
import '../../core/gamepad.dart';
import '../../core/mic_source.dart';
import '../../core/host_files.dart';
import '../../core/models.dart';
import '../../core/native_client.dart';
import '../../core/quality_store.dart';
import '../../core/orientation.dart';
import '../../core/scancodes.dart';
import '../../core/strings.dart';
import '../../core/theme.dart';
import '../files/files_sheet.dart';
import '../terminal/terminal_page.dart';
import 'link_meter.dart';
import 'remote_view_transform.dart';
import 'two_finger_trackpad.dart';
import 'virtual_controls_layer.dart';
import 'virtual_mouse.dart';
import 'window_picker.dart';

/// Remote session screen.
///
/// Layout: video fills the screen, a floating icon
/// rail sits on the right edge, and the rail's "Panneau" button slides out a
/// panel with quick actions (quit, switch screen, rotate, fullscreen, sound)
/// plus display/input/security groups and the Windows tools.
class SessionPage extends StatefulWidget {
  const SessionPage({
    super.key,
    required this.device,
    this.initialTool = SessionTool.none,
    this.assistDeviceId,
    this.assistCode,
  });

  final Device device;

  /// Opens a tool as soon as the session exists. Desktop device cards use this
  /// so File transfer and Terminal start the session themselves.
  final SessionTool initialTool;

  /// Host assistance ID and one-time code when this session was started from
  /// the remote-assistance panel. Both null for an account session.
  final String? assistDeviceId;
  final String? assistCode;

  @override
  State<SessionPage> createState() => _SessionPageState();
}

/// How touch input is interpreted.
///
/// `relative` is the game mouse: a finger drag sends a relative delta and the
/// host injects a bare mouse move, so pointer-lock FPS cameras turn instead of
/// the cursor snapping to an absolute position.
enum InputMode { touch, cursor, relative }

class _SessionPageState extends State<SessionPage> with WidgetsBindingObserver {
  /// Quality picked during this session. Null until the user picks one.
  LanQuality? _chosenQuality;

  /// Quality remembered from earlier sessions on the user's own network.
  LanQuality? _savedQuality;

  /// Bitrate last sent to the PC.
  int? _sentKbps;

  bool get _onLan => _session?.stats.value['transport'] == 'lan';

  /// The remembered choice counts on the same network only: over the internet
  /// a high one would cost mobile data and lag.
  LanQuality get _quality =>
      _chosenQuality ??
      (_onLan
          ? _savedQuality ?? const LanQuality(QualityPreset.quality, null)
          : const LanQuality(QualityPreset.performance, null));

  QualityPreset get _preset => _quality.preset;
  set _preset(QualityPreset value) =>
      _chosenQuality = LanQuality(value, _quality.customKbps);
  int _fps = 60;

  /// The user picked a frame rate, so the session no longer picks one.
  bool _fpsChosen = false;

  /// Last automatic rate looked at, so a refused one is not checked again on
  /// every stats update.
  (int, int, int)? _fpsChecked;

  /// Last screen refresh rate seen, to log only changes.
  double _screenHz = -1;
  String _codec = 'h264';
  String _appliedCodec = 'h264';

  /// Free-form bitrate override. Null means "follow the selected preset".
  int? get _customBitrateKbps => _quality.customKbps;
  set _customBitrateKbps(int? value) =>
      _chosenQuality = LanQuality(_quality.preset, value);

  int get _bitrateKbps =>
      _customBitrateKbps ??
      presetBitrateKbps(
        _preset,
        _fps,
        lan: _onLan,
      );

  String get _qualityLabel =>
      _customBitrateKbps == null ? _preset.label : bitrateLabel(_bitrateKbps);

  InputMode _inputMode = InputMode.touch;
  bool _vkEnabled = false;

  /// Input mode to restore when the on-screen controller is turned off.
  InputMode? _modeBeforeVk;

  /// The on-screen controller is for games, so it brings game mode (relative
  /// mouse) with it and gives the previous mode back when it closes.
  void _setVirtualControls(bool enabled) {
    if (enabled == _vkEnabled) return;
    setState(() {
      _vkEnabled = enabled;
      if (_desktop) return;
      if (enabled) {
        _modeBeforeVk = _inputMode;
        _inputMode = InputMode.relative;
      } else if (_modeBeforeVk != null) {
        if (_inputMode == InputMode.relative) _inputMode = _modeBeforeVk!;
        _modeBeforeVk = null;
      }
    });
  }

  bool _keyboardOpen = false;
  bool _panelOpen = false;

  /// Desktop chrome state. Fullscreen only hides the local chrome: Flutter has
  /// no cross-platform window API here, so the video fills the existing window.
  bool _controlCenterOpen = false;
  bool _desktopFullscreen = false;
  bool _showStatsOverlay = false;
  static const MethodChannel _dropChannel = MethodChannel('planetdesk/drop');
  bool _dropBusy = false;
  bool _recording = false;
  bool _recordingBusy = false;

  /// Desktop builds are already sitting at a real mouse and keyboard, so the
  /// touch overlays are noise and input comes straight from the PC.
  static bool get _desktop =>
      !kIsWeb &&
      (defaultTargetPlatform == TargetPlatform.windows ||
          defaultTargetPlatform == TargetPlatform.linux ||
          defaultTargetPlatform == TargetPlatform.macOS);

  /// Owns hardware key events for the picture. Focus is dropped while a local
  /// sheet or dialog is open, so typing there never reaches the remote PC.
  final FocusNode _desktopFocus = FocusNode(debugLabel: 'remote-input');

  /// Scancodes currently held on the host, so a lost focus or a polled key
  /// cannot leave a key stuck down remotely.
  final Set<int> _remoteKeysDown = <int>{};
  Timer? _hotkeyTimer;

  /// Host virtual monitor matching this device's screen. Free feature.
  bool _virtualDisplayEnabled = false;

  /// Phone microphone streamed to the PC, played into VB-CABLE there.
  final MicSource _mic = MicSource();
  bool _micOn = false;
  String _micNote = '';
  static const bool _autoVirtualDisplay = false;

  /// Whether the default (auto) decision has been made for this session.
  bool _virtualAsked = false;

  /// On-screen mouse: open, and whether it is folded into its puck.
  bool _mouseOpen = false;
  bool _mouseCollapsed = true;

  /// Centre of the expanded mouse body in global pixels. Null means "start
  /// docked at the right edge of the picture"; once dragged the position stays
  /// put for the rest of the session.
  final ValueNotifier<Offset?> _mouseCentre = ValueNotifier(null);

  bool _privacyScreen = false;
  bool _blockLocalInput = false;
  int _clipRevision = 0;
  bool _clipPrimed = false;
  int _clipImageRevision = 0;
  bool _clipImagePrimed = false;
  int _clipFilesRevision = 0;
  bool _clipFilesPrimed = false;

  /// Annotation mode: finger strokes go to the host overlay instead of the
  /// remote pointer. `_strokes` is the local echo, normalized 0..1.
  bool _annotating = false;
  final List<List<Offset>> _strokes = <List<Offset>>[];

  /// Bumped when [_strokes] changes so only the canvas repaints, instead of
  /// rebuilding the whole session on every stroke point.
  final ValueNotifier<int> _strokeRev = ValueNotifier(0);
  int _strokeId = 0;
  bool _strokeActive = false;
  final Stopwatch _strokeClock = Stopwatch();
  int _lastStrokeSentMs = -100;

  /// Host system audio: PCM pulled from the native session every 40 ms.
  final AudioSink _audioSink = AudioSink();
  final Int16List _audioBuf = Int16List(8192);
  Timer? _audioTimer;
  bool _soundOn = true;
  bool _pumping = false;

  /// Local virtual cursor used by cursor mode (normalized 0..1). It is a
  /// notifier so the on-screen mouse can follow it without rebuilding the page.
  final ValueNotifier<Offset> _cursorPos = ValueNotifier(
    const Offset(0.5, 0.5),
  );
  Offset get _cursor => _cursorPos.value;
  set _cursor(Offset value) => _cursorPos.value = value;
  int _buttons = 0;

  /// Game mode: drag deltas are multiplied by this before they reach the host.
  /// Sensitivity per input mode, saved on the device. Touch mode has no
  /// pointer to speed up, so its value scales two-finger scrolling.
  final Map<InputMode, double> _sensitivity = {
    InputMode.touch: 1.0,
    InputMode.cursor: 1.0,
    InputMode.relative: 1.5,
  };
  double get _mouseSensitivity => _sensitivity[_inputMode] ?? 1.0;

  static File get _sensitivityFile {
    String dir;
    if (Platform.isAndroid || Platform.isIOS) {
      dir = '/data/data/com.hopollo.planetdesk/files';
    } else if (Platform.isWindows &&
        (Platform.environment['APPDATA'] ?? '').isNotEmpty) {
      dir = '${Platform.environment['APPDATA']}\\PlanetDesk';
    } else {
      dir = '${Platform.environment['HOME'] ?? '.'}/.planetdesk';
    }
    return File('$dir${Platform.pathSeparator}mouse_sensitivity.json');
  }

  Future<void> _loadSensitivity() async {
    try {
      final file = _sensitivityFile;
      if (!await file.exists()) return;
      final json = jsonDecode(await file.readAsString());
      if (json is! Map || !mounted) return;
      setState(() {
        for (final mode in InputMode.values) {
          final v = json[mode.name];
          if (v is num) _sensitivity[mode] = v.toDouble().clamp(0.5, 4.0);
        }
      });
    } catch (_) {
      // Best effort: defaults still work.
    }
  }

  Timer? _sensitivitySave;

  void _setMouseSensitivity(double value) {
    setState(() => _sensitivity[_inputMode] = value);
    _sensitivitySave?.cancel();
    _sensitivitySave = Timer(const Duration(milliseconds: 400), () async {
      try {
        final file = _sensitivityFile;
        await file.parent.create(recursive: true);
        await file.writeAsString(
          jsonEncode({
            for (final e in _sensitivity.entries) e.key.name: e.value,
          }),
          flush: true,
        );
      } catch (_) {}
    });
  }

  /// Finger travel in the current relative-mode touch, used to tell a tap
  /// (click) from a drag (look around).
  double _relativeTravel = 0;

  /// Two pointers on the picture behave like a laptop trackpad in every mouse
  /// mode: the centroid scrolls, a short still tap right-clicks.
  final TwoFingerTrackpad _trackpad = TwoFingerTrackpad();

  /// Pinch zoom and pan of the streamed picture. Input mapping and the native
  /// SurfaceView rect both read it, so they always agree.
  RemoteViewTransform _view = const RemoteViewTransform();

  /// Picture shift that keeps the expanded on-screen mouse on screen.
  Offset _mouseNudge = Offset.zero;
  RemoteViewTransform get _shownView =>
      _mouseNudge == Offset.zero ? _baseView : _baseView.withNudge(_mouseNudge);

  /// [_view], or while typing on a phone/tablet, the keyboard view: the
  /// picture keeps the full width (readable text) and is scrolled so the row
  /// the user was working on stays visible above the keyboard. A manual pinch
  /// zoom wins over it.
  RemoteViewTransform get _baseView {
    if (!_keyboardOpen || _desktop || !_view.isIdentity) return _view;
    final render = _videoKey.currentContext?.findRenderObject();
    final image = _session?.videoSize.value ?? _streamSize;
    if (render is! RenderBox || !render.hasSize || image == null) return _view;
    final box = render.size;
    _typingBox = box;
    const fit = RemoteViewTransform();
    final base = fit.baseRect(box, image);
    if (base.isEmpty || base.width >= box.width - 1) return _view;
    final scale = (box.width / base.width).clamp(
      RemoteViewTransform.minScale,
      RemoteViewTransform.maxScale,
    );
    // The clicked row sits low in the visible area, right above the
    // keyboard, leaving what is above it (the text already typed) in view.
    final centreY = box.height * 0.75;
    final focusY = base.top + _typingFocusY * base.height;
    // toLocal maps y to centre + (y - centre) * scale + pan, so this pan puts
    // the clicked row exactly on centreY. (Scaling the whole gap pushed rows
    // in the middle of the screen down under the keyboard.)
    final mid = box.height / 2;
    final rowPan = Offset(0, centreY - mid - (focusY - mid) * scale);
    var next = RemoteViewTransform(
      scale: scale,
      pan: rowPan,
    ).clamped(box, image);
    // Rows near the bottom (the taskbar) would otherwise leave the last
    // slice of the picture under the phone keyboard. Pin the picture's
    // bottom edge to the top of the keyboard instead, as long as the
    // clicked row stays fully visible when the picture is pulled up that
    // far; rows higher up keep the 75% placement.
    if (next.viewRect(box, image).bottom > box.height + 0.5) {
      final pinned = RemoteViewTransform(
        scale: scale,
        pan: rowPan,
      ).bottomPinned(box, image);
      final rowY = pinned.toLocal(Offset(0.5, _typingFocusY), box, image).dy;
      if (rowY >= 2 && rowY <= box.height - 2) next = pinned;
    }
    return next;
  }

  /// Normalized row kept in view while typing, taken when the keyboard opens.
  double _typingFocusY = 0.5;

  /// Where the user last clicked on the PC (normalized): usually the field
  /// being typed into, so the typing view keeps it just above the keyboard.
  Offset? _lastClick;

  /// Video box size the typing view was last computed for. The box shrinks
  /// over a few frames while the phone keyboard animates in, so a size
  /// change schedules one more build to keep the view in step.
  Size? _typingBox;

  /// Phone keyboard height seen on the previous build, to spot it closing.
  double _lastImeInset = 0;
  Timer? _imeCloseTimer;

  /// Tab shown in the key strip; only tab 0 uses the phone keyboard.
  int _keyboardTab = 0;

  void _setKeyboardOpen(bool open) {
    _keyboardTab = 0;
    if (open) _typingFocusY = (_lastClick ?? _cursor).dy.clamp(0.0, 1.0);
    setState(() => _keyboardOpen = open);
  }

  /// Fingers currently down on the on-screen mouse, by global position. A
  /// finger held at a screen edge keeps pushing the pointer that way, so one
  /// held swipe reaches the far side instead of many swipes.
  final Map<int, Offset> _mouseFingers = {};

  /// True once a finger on the mouse actually dragged (not the wheel).
  bool _mouseDragging = false;
  Timer? _edgeTimer;

  /// Last value sent to the host for hiding its streamed pointer.
  bool? _cursorHiddenSent;

  /// Scroll lock parks the wheel so a stray swipe cannot scroll the game.
  bool _scrollLocked = false;

  NativeSession? _session;
  GamepadInput? _gamepad;
  String? _nativeError;

  /// How long the first picture may take before the page stops spinning.
  static const _connectTimeout = Duration(seconds: 10);
  Timer? _connectTimer;

  /// Set when no picture arrived within [_connectTimeout]. The session keeps
  /// trying, so a late picture still replaces the error by itself.
  bool _connectTimedOut = false;

  /// Stream error reported in [NativeSession.stats], with the sign-in flag.
  /// A record has value equality, so the video only rebuilds when it changes.
  final ValueNotifier<(String, bool)> _videoFailure = ValueNotifier((
    '',
    false,
  ));

  @override
  void initState() {
    super.initState();
    _loadSensitivity();
    QualityStore.load().then((saved) {
      if (mounted && saved != null && _savedQuality == null) {
        setState(() => _savedQuality = saved);
      }
    });
    // The feed runs landscape and full screen;
    // both landscape sides are allowed so the phone can be flipped.
    SystemChrome.setPreferredOrientations(const [
      DeviceOrientation.landscapeLeft,
      DeviceOrientation.landscapeRight,
    ]).then((_) {
      // Ignore the rotation lock so both landscape sides work.
      if (defaultTargetPlatform == TargetPlatform.android && !_desktop) {
        const MethodChannel(
          'planetdesk/orientation',
        ).invokeMethod('sensorLandscape').catchError((_) => null);
      }
    });
    SystemChrome.setEnabledSystemUIMode(SystemUiMode.immersiveSticky);
    if (_desktop) {
      WidgetsBinding.instance.addObserver(this);
      _desktopFocus.addListener(_onDesktopFocusChanged);
      if (Platform.isWindows) {
        _dropChannel.setMethodCallHandler(_handleDropCall);
      }
      // Windows keeps Win and Alt+Tab for itself; the hook hands them to us.
      try {
        NativeSession.startDesktopHotkeys();
      } catch (e) {
        debugPrint('desktop hotkeys unavailable: $e');
      }
      _hotkeyTimer = Timer.periodic(
        const Duration(milliseconds: 8),
        (_) => _drainDesktopHotkeys(),
      );
    }
    try {
      final session = NativeSession.create();
      // The relay id is what the off-LAN fallback dials when this phone is not
      // on the host's network; a typed address has none and stays direct.
      _startSession(session);
      session.stats.addListener(_onStatsChanged);
      _session = session;
      _gamepad = GamepadInput(
        (index, buttons, lt, rt, lx, ly, rx, ry) =>
            session.gamepad(index, buttons, lt, rt, lx, ly, rx, ry),
      )..start();
      _audioTimer = Timer.periodic(
        const Duration(milliseconds: 40),
        (_) => _pumpAudio(),
      );
      if (widget.initialTool != SessionTool.none) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (!mounted) return;
          switch (widget.initialTool) {
            case SessionTool.files:
              _openFiles(context, FilesMode.fromPc);
            case SessionTool.terminal:
              _openTerminal(context);
            case SessionTool.none:
              break;
          }
        });
      }
    } catch (e) {
      debugPrint('native session start failed: $e');
      _nativeError = 'The connection could not be started.';
    }
  }

  /// Shows "Could not reach the PC" when no picture came in time. A PC that
  /// is already linked but still starting its encoder (slow GPUs take 5-10 s)
  /// gets [_linkedGrace] more before the page gives up on it.
  void _armConnectTimer(NativeSession session, Duration wait) {
    _connectTimer?.cancel();
    _connectTimer = Timer(wait, () {
      if (!mounted || !identical(_session, session)) return;
      final hasPicture =
          session.image.value != null || session.videoSize.value != null;
      if (hasPicture || _videoFailure.value.$1.isNotEmpty) return;
      final linked = session.stats.value['connected'] == true;
      if (linked && wait == _connectTimeout) {
        _armConnectTimer(session, _linkedGrace);
        return;
      }
      setState(() => _connectTimedOut = true);
    });
  }

  static const _linkedGrace = Duration(seconds: 20);

  /// Connects [session] to the host without letting a rejected future escape
  /// as an unhandled error; a failure becomes the page's native error instead.
  void _startSession(NativeSession session) {
    unawaited(DeviceStore.instance.markUsed(widget.device.id));
    _connectTimedOut = false;
    _connectTimer?.cancel();
    _armConnectTimer(session, _connectTimeout);
    unawaited(session.matchDisplay(_fps));
    unawaited(
      session
          .connect(
            widget.device.address,
            deviceId: widget.device.relayId,
            lanCertHash: widget.device.lanCertHash,
            assistDeviceId: widget.assistDeviceId,
            assistCode: widget.assistCode,
          )
          .then((_) {
            // A new native session starts from its own defaults.
            if (!mounted || !identical(_session, session)) return;
            _appliedCodec = 'h264';
            _applyQuality();
          })
          .catchError((Object error) {
            debugPrint('native session connect failed: $error');
            if (!mounted) return;
            setState(
              () => _nativeError = 'The connection could not be started.',
            );
          }),
    );
  }

  /// Pulls the newest host audio chunk and hands it to the platform sink.
  Future<void> _pumpAudio() async {
    final session = _session;
    if (session == null || !_soundOn || _pumping) return;
    final stats = session.stats.value;
    final rate = (stats['audio_rate'] as num?)?.toInt() ?? 0;
    final channels = (stats['audio_channels'] as num?)?.toInt() ?? 0;
    if (rate == 0 || channels == 0) return;
    _pumping = true;
    try {
      if (!await _audioSink.open(rate, channels)) return;
      // Drain everything queued since the last tick; the native side keeps
      // a short backlog instead of only the newest chunk.
      for (var i = 0; i < 4; i++) {
        final n = session.readAudio(_audioBuf);
        if (n <= 0) break;
        await _audioSink.write(Int16List.sublistView(_audioBuf, 0, n));
        if (n < _audioBuf.length) break;
      }
    } finally {
      _pumping = false;
    }
  }

  void _toggleSound() {
    final next = !_soundOn;
    setState(() => _soundOn = next);
    _session?.setAudioEnabled(next);
    if (!next) _audioSink.close();
  }

  /// Starts or stops recording the incoming stream to an MP4 on this PC.
  Future<void> _toggleRecording(bool enabled) async {
    final session = _session;
    if (session == null || _recordingBusy) return;
    final messenger = ScaffoldMessenger.maybeOf(context);
    _recordingBusy = true;
    try {
      if (enabled) {
        final path = _nextRecordingPath();
        final started = session.startRecording(path);
        session.refreshStats();
        if (!started) {
          final error = session.stats.value['recording_error'] as String? ?? '';
          messenger?.showSnackBar(
            SnackBar(
              content: Text(
                error.isEmpty
                    ? 'Could not start recording'
                    : 'Could not start recording: $error',
              ),
            ),
          );
          return;
        }
        messenger?.showSnackBar(
          SnackBar(
            duration: const Duration(seconds: 3),
            content: Text('Recording to $path'),
          ),
        );
      } else {
        final result = session.stopRecording();
        session.refreshStats();
        final stats = session.stats.value;
        final path = stats['recording_path'] as String? ?? '';
        final error = stats['recording_error'] as String? ?? '';
        final String message;
        if (result == 1) {
          message = path.isEmpty
              ? 'Recording saved'
              : 'Recording saved to $path';
        } else if (result == 0) {
          message = 'No recording was running';
        } else {
          message = error.isEmpty
              ? 'Recording could not be saved'
              : 'Recording could not be saved: $error';
        }
        messenger?.showSnackBar(
          SnackBar(
            duration: const Duration(seconds: 4),
            content: Text(message),
          ),
        );
      }
    } finally {
      _recordingBusy = false;
    }
  }

  static String _nextRecordingPath() {
    final home =
        Platform.environment['USERPROFILE'] ??
        Platform.environment['HOME'] ??
        Directory.current.path;
    final sep = Platform.pathSeparator;
    final now = DateTime.now();
    String two(int value) => value.toString().padLeft(2, '0');
    final stamp =
        '${now.year}${two(now.month)}${two(now.day)}-'
        '${two(now.hour)}${two(now.minute)}${two(now.second)}';
    return '$home${sep}Videos${sep}PlanetDesk${sep}planetdesk-$stamp.mp4';
  }

  Future<void> _handleDropCall(MethodCall call) async {
    if (call.method != 'filesDropped') return;
    final raw = call.arguments;
    if (raw is! List) return;
    final paths = raw
        .whereType<String>()
        .where((path) => path.isNotEmpty)
        .toList();
    if (paths.isEmpty) return;
    await _sendDroppedFiles(paths);
  }

  /// Uploads files dropped onto the controller window to the PC's received
  /// files folder. Folders are skipped until recursive transfer exists.
  Future<void> _sendDroppedFiles(List<String> paths) async {
    final messenger = ScaffoldMessenger.maybeOf(context);
    final session = _session;
    if (session == null) {
      messenger?.showSnackBar(
        const SnackBar(
          content: Text('Connect to the PC before dropping files'),
        ),
      );
      return;
    }
    if (_dropBusy) {
      messenger?.showSnackBar(
        const SnackBar(
          content: Text('Still sending the previous dropped files'),
        ),
      );
      return;
    }
    final files = <File>[];
    var skipped = 0;
    for (final path in paths) {
      if (FileSystemEntity.typeSync(path) == FileSystemEntityType.file) {
        files.add(File(path));
      } else {
        skipped++;
      }
    }
    if (files.isEmpty) {
      messenger?.showSnackBar(
        SnackBar(
          content: Text(
            skipped > 0 ? 'Folders cannot be dropped yet' : 'No files to send',
          ),
        ),
      );
      return;
    }
    _dropBusy = true;
    final label = files.length == 1
        ? HostFiles.localName(files.first.path)
        : '${files.length} files';
    messenger?.showSnackBar(
      SnackBar(
        content: Text('Sending $label to the PC...'),
        duration: const Duration(minutes: 30),
      ),
    );
    final api = HostFiles(session);
    var sent = 0;
    String? firstPath;
    String? lastError;
    try {
      for (final file in files) {
        try {
          final remote = await api.dropFile(file);
          firstPath ??= remote;
          sent++;
        } catch (e) {
          lastError = e.toString();
        }
      }
    } finally {
      _dropBusy = false;
    }
    if (!mounted) return;
    messenger?.hideCurrentSnackBar();
    final String message;
    if (sent == 0) {
      message = 'Could not send $label: ${lastError ?? 'transfer failed'}';
    } else if (sent == files.length) {
      final destination = files.length == 1
          ? firstPath!
          : _parentPath(firstPath!);
      message = files.length == 1
          ? 'Saved to $destination'
          : 'Saved $sent files to $destination';
    } else {
      message =
          'Sent $sent of ${files.length} files. ${lastError ?? 'Some files failed'}';
    }
    messenger?.showSnackBar(
      SnackBar(content: Text(message), duration: const Duration(seconds: 5)),
    );
  }

  static String _parentPath(String path) {
    final cut = path.lastIndexOf(RegExp(r'[\\/]'));
    return cut > 0 ? path.substring(0, cut) : path;
  }

  void _togglePrivacyScreen(bool enabled) {
    final blockInput = enabled && _blockLocalInput;
    setState(() {
      _privacyScreen = enabled;
      if (!enabled) _blockLocalInput = false;
    });
    _session?.setPrivacyScreen(enabled, blockInput: blockInput);
    ScaffoldMessenger.maybeOf(context)?.showSnackBar(
      SnackBar(
        duration: const Duration(seconds: 2),
        content: Text(enabled ? 'Host screen blanked' : 'Host screen restored'),
      ),
    );
  }

  void _toggleBlockLocalInput(bool enabled) {
    if (!_privacyScreen) return;
    setState(() => _blockLocalInput = enabled);
    _session?.setPrivacyScreen(true, blockInput: enabled);
    ScaffoldMessenger.maybeOf(context)?.showSnackBar(
      SnackBar(
        duration: const Duration(seconds: 2),
        content: Text(
          enabled
              ? 'Local keyboard and mouse blocked'
              : 'Local keyboard and mouse released',
        ),
      ),
    );
  }

  /// Turns annotation mode on or off. Leaving it drops the local echo and
  /// closes the host overlay; entering it starts a fresh canvas.
  void _toggleAnnotate() {
    final next = !_annotating;
    if (next) {
      _strokeClock
        ..reset()
        ..start();
    } else {
      _strokeClock.stop();
    }
    setState(() {
      _annotating = next;
      if (!next) {
        _strokes.clear();
        _strokeActive = false;
      }
    });
    _session?.setDrawEnabled(next);
  }

  /// Starts a stroke at [local]; the point is echoed locally and sent as phase 1.
  void _beginStroke(Offset local, Size box, Size image) {
    final p = _toNormalized(local, box, image);
    if (p == null) return;
    _strokeActive = true;
    _strokeId += 1;
    _lastStrokeSentMs = -100;
    _strokes.add(<Offset>[p]);
    _session?.drawStroke(_strokeId, 1, p.dx, p.dy);
    _strokeRev.value++;
  }

  /// Appends a point to the live stroke. Moves reach the host at ~60/s so a
  /// fast drag does not flood the control stream; the echo stays smooth.
  void _continueStroke(Offset local, Size box, Size image) {
    if (!_strokeActive) return;
    final p = _toNormalized(local, box, image);
    if (p == null) return;
    _strokes.last.add(p);
    final now = _strokeClock.elapsedMilliseconds;
    if (now - _lastStrokeSentMs >= 16) {
      _lastStrokeSentMs = now;
      _session?.drawStroke(_strokeId, 2, p.dx, p.dy);
    }
    _strokeRev.value++;
  }

  /// Finishes the live stroke with phase 3 at the last known point.
  void _endStroke(Offset local, Size box, Size image) {
    if (!_strokeActive) return;
    _strokeActive = false;
    final p = _toNormalized(local, box, image);
    if (p != null) {
      _strokes.last.add(p);
    }
    final end =
        p ??
        (_strokes.last.isNotEmpty ? _strokes.last.last : const Offset(0, 0));
    _session?.drawStroke(_strokeId, 3, end.dx, end.dy);
    _strokeRev.value++;
  }

  /// Clears the canvas on the host and locally.
  void _clearAnnotations() {
    _session?.clearDraw();
    _strokes.clear();
    _strokeActive = false;
    _strokeRev.value++;
  }

  /// Surfaces text copied on the host so it can be pasted on the phone.
  void _onStatsChanged() {
    final stats = _session?.stats.value;
    if (stats == null) return;
    final recording = stats['recording'] == true;
    if (recording != _recording) {
      setState(() => _recording = recording);
    }
    final failure = stats['error'] as String? ?? '';
    final signIn = stats['sign_in_required'] == true;
    final next = (failure, signIn);
    if (_videoFailure.value != next) _videoFailure.value = next;
    _maybeEnableVirtualDisplay(stats);
    _followWindow(stats);
    unawaited(_autoQuality(stats));
    // One-way mouse: the app drives the PC pointer, never the reverse.
    _handleClipboardText(stats);
    _handleClipboardImage(stats);
    _handleClipboardFiles(stats);
    _maybeRenewSession(stats);
  }

  bool _autoBusy = false;

  int _windowNoticeRev = 0;

  /// Window to ask for again once a restarted session is up, 0 for none.
  int _restoreWindow = 0;

  /// Tells the user when the streamed window stops being shown, and re-selects
  /// it after [_restartSession].
  void _followWindow(Map<String, dynamic> stats) {
    if (_restoreWindow != 0 &&
        stats['window_supported'] == true &&
        ((stats['frames'] as num?) ?? 0) > 0) {
      final id = _restoreWindow;
      _restoreWindow = 0;
      _session?.selectWindow(id);
    }
    final rev = (stats['window_status_rev'] as num?)?.toInt() ?? 0;
    if (rev == _windowNoticeRev) return;
    _windowNoticeRev = rev;
    final notice = PdStrings.of(
      context,
    ).windowStatus(stats['window_status'] as String? ?? '');
    if (notice == null) return;
    ScaffoldMessenger.maybeOf(
      context,
    )?.showSnackBar(SnackBar(content: Text(notice)));
  }

  /// Settles the frame rate first, then the bitrate, so the PC's encoder
  /// restarts once and not twice. A quality picked by hand is left alone.
  Future<void> _autoQuality(Map<String, dynamic> stats) async {
    if (_autoBusy) return;
    _autoBusy = true;
    try {
      await _autoFps(stats);
    } finally {
      _autoBusy = false;
    }
    final transport = stats['transport'] as String? ?? '';
    if (!mounted || stats['connected'] != true || transport.isEmpty) return;
    if (_chosenQuality == null && _bitrateKbps != _sentKbps) _applyQuality();
  }

  DateTime? _lastRenew;

  /// Streams at 90 or 120 fps when the phone's screen really runs that fast
  /// (battery saver and the system's own setting can hold it at 60), its
  /// decoder keeps up and the PC is on the same network. Over the internet it
  /// stays at 60: more frames there cost mobile data and sharpness. It never
  /// follows the screen down, since some phones change rate all the time and
  /// every change restarts the PC's encoder.
  Future<void> _autoFps(Map<String, dynamic> stats) async {
    final session = _session;
    if (_fpsChosen || session == null || !mounted) return;
    final transport = stats['transport'] as String? ?? '';
    final width = (stats['width'] as num?)?.toInt() ?? 0;
    final height = (stats['height'] as num?)?.toInt() ?? 0;
    if (stats['connected'] != true || transport.isEmpty || width == 0) return;
    final lan = transport == 'lan';
    final hz = lan ? await session.screenRate() : 0.0;
    if (!mounted || _fpsChosen || !identical(_session, session)) return;
    if (lan && hz != _screenHz) {
      _screenHz = hz;
      debugPrint(
        'PD screen at $hz Hz (Flutter says '
        '${View.of(context).display.refreshRate}), stream at $_fps fps',
      );
    }
    final target = autoFrameRate(hz);
    if (target == _fps || (lan && target < _fps)) return;
    final check = (width, height, target);
    if (target > 60) {
      if (_fpsChecked == check) return;
      _fpsChecked = check;
      if (!await session.canDecode(width, height, target)) {
        debugPrint('PD decoder refuses ${width}x$height at $target fps');
        return;
      }
      if (!mounted || _fpsChosen || !identical(_session, session)) return;
    } else {
      _fpsChecked = null;
    }
    debugPrint('PD automatic frame rate: $target');
    setState(() => _fps = target);
    _applyQuality();
  }

  /// The sign-in token is short-lived. When a long session reconnects with a
  /// stale one, start a fresh session (it fetches a new token) instead of
  /// showing an error. At most once a minute so a real refusal still shows.
  void _maybeRenewSession(Map<String, dynamic> stats) {
    final error = stats['error'] as String? ?? '';
    if (error != 'session expired') return;
    final now = DateTime.now();
    final last = _lastRenew;
    if (last != null && now.difference(last) < const Duration(minutes: 1)) {
      return;
    }
    _lastRenew = now;
    debugPrint('PD session token expired, renewing');
    Future.microtask(() async {
      // A stale token can be rejected before its local expiry clock passes,
      // so force a real refresh before starting the replacement session.
      final token = await Account.instance.idToken(forceRefresh: true);
      if (token == null || token.isEmpty) return;
      await _retryWithPassword(NativeSession.accessPassword);
    });
  }

  void _handleClipboardText(Map<String, dynamic> stats) {
    final rev = (stats['clipboard_rev'] as num?)?.toInt() ?? 0;
    final text = stats['clipboard'] as String?;
    if (rev <= _clipRevision || text == null || text.isEmpty) {
      _clipRevision = rev > _clipRevision ? rev : _clipRevision;
      return;
    }
    _clipRevision = rev;
    // The host pushes its current clipboard as soon as a session opens. That is
    // state, not news: only announce text copied while the session is live.
    if (!_clipPrimed) {
      _clipPrimed = true;
      return;
    }
    final messenger = ScaffoldMessenger.maybeOf(context);
    if (messenger == null) return;
    final preview = text.length > 60 ? '${text.substring(0, 60)}…' : text;
    showClipboardBanner(
      messenger,
      'PC clipboard: $preview',
      onCopy: () => Clipboard.setData(ClipboardData(text: text)),
    );
  }

  void _handleClipboardImage(Map<String, dynamic> stats) {
    final rev = (stats['clipboard_image_rev'] as num?)?.toInt() ?? 0;
    if (rev <= _clipImageRevision) return;
    _clipImageRevision = rev;
    final len = (stats['clipboard_image_len'] as num?)?.toInt() ?? 0;
    if (len <= 0) return;
    if (!_clipImagePrimed) {
      _clipImagePrimed = true;
      return;
    }
    final messenger = ScaffoldMessenger.maybeOf(context);
    if (messenger == null) return;
    showClipboardBanner(
      messenger,
      'Image copied on the PC',
      onCopy: () async {
        final png = _session?.clipboardImage();
        if (png != null) await _copyImageToPhone(png);
      },
    );
  }

  void _handleClipboardFiles(Map<String, dynamic> stats) {
    final rev = (stats['clipboard_files_rev'] as num?)?.toInt() ?? 0;
    if (rev <= _clipFilesRevision) return;
    _clipFilesRevision = rev;
    if (!_clipFilesPrimed) {
      _clipFilesPrimed = true;
      return;
    }
    final files = _clipboardFiles();
    if (files.isEmpty) return;
    final messenger = ScaffoldMessenger.maybeOf(context);
    if (messenger == null) return;
    final label = files.length == 1
        ? files.first['name'] as String? ?? '1 file'
        : '${files.length} files';
    showClipboardBanner(messenger, 'Copied on the PC: $label');
  }

  List<Map<String, dynamic>> _clipboardFiles() {
    return _parseFiles(_session?.clipboardFilesJson() ?? '[]');
  }

  /// Puts [png] on the phone clipboard through the native channel.
  Future<bool> _copyImageToPhone(Uint8List png) async {
    try {
      const channel = MethodChannel('planetdesk/clipboard');
      final ok = await channel.invokeMethod<bool>('setImage', png);
      return ok ?? false;
    } catch (e) {
      debugPrint('phone clipboard image unavailable: $e');
      return false;
    }
  }

  /// PNG currently on the phone clipboard, or null when it holds no image.
  Future<Uint8List?> _phoneClipboardImage() async {
    try {
      const channel = MethodChannel('planetdesk/clipboard');
      return await channel.invokeMethod<Uint8List>('getImage');
    } catch (e) {
      return null;
    }
  }

  /// Turns the virtual monitor on the first time the host lists its screens,
  /// when this device's resolution does not match the host's. Same-size screens
  /// gain nothing, so the feature stays off there.
  void _maybeEnableVirtualDisplay(Map<String, dynamic> stats) {
    // The virtual monitor is opt-in from the Display sheet. Never create it
    // automatically on connect.
    if (!_autoVirtualDisplay) return;
    if (_virtualAsked) return;
    final displays =
        (stats['displays'] as List?)?.cast<Map<String, dynamic>>() ??
        const <Map<String, dynamic>>[];
    if (displays.isEmpty) return;
    _virtualAsked = true;
    if (stats['virtual_supported'] != true || !mounted) return;
    final host = displays.firstWhere(
      (d) => d['primary'] == true && d['virtual'] != true,
      orElse: () => displays.firstWhere(
        (d) => d['virtual'] != true,
        orElse: () => displays.first,
      ),
    );
    final device = MediaQuery.of(context);
    final width = (device.size.width * device.devicePixelRatio).round();
    final height = (device.size.height * device.devicePixelRatio).round();
    final hostWidth = (host['width'] as num?)?.toInt() ?? 0;
    final hostHeight = (host['height'] as num?)?.toInt() ?? 0;
    final sameScreen =
        (width - hostWidth).abs() <= 32 && (height - hostHeight).abs() <= 32;
    if (sameScreen || width < 320 || height < 200) return;
    _virtualDisplayEnabled = true;
    // Stats arrive during frame production; rebuild once it is safe.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      setState(() {});
      _applyVirtualDisplay();
    });
  }

  /// Sends the current virtual monitor choice with this device's native mode.
  void _applyVirtualDisplay() {
    final session = _session;
    if (session == null || !mounted) return;
    final device = MediaQuery.of(context);
    final width = (device.size.width * device.devicePixelRatio).round();
    final height = (device.size.height * device.devicePixelRatio).round();
    final refresh = View.of(context).display.refreshRate.round().clamp(24, 240);
    session.setVirtualDisplay(
      enabled: _virtualDisplayEnabled,
      width: width,
      height: height,
      refreshHz: refresh,
    );
  }

  @override
  void dispose() {
    if (_desktop) {
      WidgetsBinding.instance.removeObserver(this);
      _hotkeyTimer?.cancel();
      _desktopFocus.removeListener(_onDesktopFocusChanged);
      _desktopFocus.dispose();
      if (Platform.isWindows) _dropChannel.setMethodCallHandler(null);
      NativeSession.stopDesktopHotkeys();
      _releaseRemoteKeys();
    }
    _audioTimer?.cancel();
    _connectTimer?.cancel();
    _cursorPos.dispose();
    _mouseCentre.dispose();
    _strokeRev.dispose();
    _videoFailure.dispose();
    _edgeTimer?.cancel();
    _imeCloseTimer?.cancel();
    _audioSink.close();
    _gamepad?.stop();
    _mic.stop();
    // Never leave the PC annotated once the view is gone, and do not keep the
    // host password in memory after the session that used it.
    _session?.setDrawEnabled(false);
    NativeSession.accessPassword = '';
    _session?.stats.removeListener(_onStatsChanged);
    _session?.dispose();
    useAppOrientation();
    SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge);
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    // Switching to another app drops the focus that the hook relies on, so
    // nothing is left holding a key down on the host.
    if (state != AppLifecycleState.resumed) {
      _releaseRemoteKeys();
    } else {
      // Timers are paused in the background; push a current token in case the
      // session reconnect lands before the periodic refresh ticks again.
      unawaited(_session?.refreshAuthToken() ?? Future<void>.value());
    }
  }

  void _onDesktopFocusChanged() {
    if (!_desktopFocus.hasFocus) _releaseRemoteKeys();
  }

  /// Sends a key transition unless it is already the current state.
  void _sendRemoteKey(int scancode, bool down) {
    final session = _session;
    if (session == null) return;
    if (down) {
      if (!_remoteKeysDown.add(scancode)) return;
    } else if (!_remoteKeysDown.remove(scancode)) {
      return;
    }
    session.key(scancode, down: down);
  }

  void _releaseRemoteKeys() {
    final session = _session;
    if (session != null) {
      for (final scancode in _remoteKeysDown) {
        session.key(scancode, down: false);
      }
    }
    _remoteKeysDown.clear();
  }

  /// Forwards Win and Alt+Tab captured by the Windows hook, in hook order.
  void _drainDesktopHotkeys() {
    if (!mounted || _session == null) return;
    for (final packed in NativeSession.pollDesktopHotkeys()) {
      _sendRemoteKey(packed >> 1, packed & 1 == 1);
    }
  }

  /// Hardware keyboard of the controller PC, mapped to host scancodes.
  KeyEventResult _onDesktopKeyEvent(FocusNode node, KeyEvent event) {
    if (!_desktop || _session == null) return KeyEventResult.ignored;
    final scancode = desktopScancodeForHid(
      event.physicalKey.usbHidUsage & 0xFF,
    );
    if (scancode == null) return KeyEventResult.ignored;
    if (event is KeyUpEvent) {
      _sendRemoteKey(scancode, false);
      return KeyEventResult.handled;
    }
    if (event is KeyRepeatEvent) {
      // Windows repeats a held key on the host, not here, so forward it.
      _remoteKeysDown.add(scancode);
      _session?.key(scancode, down: true);
      return KeyEventResult.handled;
    }
    _sendRemoteKey(scancode, true);
    return KeyEventResult.handled;
  }

  /// Starts or stops streaming the phone microphone to the PC.
  Future<void> _setMic(bool on) async {
    if (!on) {
      await _mic.stop();
      _session?.micAudio(Int16List(0));
      if (mounted) {
        setState(() {
          _micOn = false;
          _micNote = '';
        });
      }
      return;
    }
    final result = await _mic.start((pcm) => _session?.micAudio(pcm));
    if (!mounted) {
      await _mic.stop();
      return;
    }
    setState(() {
      _micOn = result == 'ok';
      _micNote = switch (result) {
        'ok' => '',
        'denied' => 'Allow the microphone for PlanetDesk in Android settings',
        'unsupported' => 'Not available on this device',
        _ => 'Could not open the phone microphone',
      };
    });
  }

  /// Applies [password] and rebuilds the native session against the same PC.
  ///
  /// The host closes an unauthenticated link, so the only way to retry is a
  /// fresh session; the gamepad keeps a callback bound to the session object
  /// and is rebuilt with it.
  Future<void> _retryWithPassword(String password) async {
    NativeSession.accessPassword = password;
    await _restartSession();
  }

  /// Drops the current native session and dials the same PC again.
  Future<void> _restartSession() async {
    _connectTimer?.cancel();
    _connectTimedOut = false;
    _videoFailure.value = ('', false);
    _gamepad?.stop();
    _gamepad = null;
    _mic.stop();
    _micOn = false;
    final previous = _session;
    _session = null;
    final window =
        (previous?.stats.value['window_selected'] as num?)?.toInt() ?? 0;
    if (window != 0) _restoreWindow = window;
    _windowNoticeRev = 0;
    previous?.stats.removeListener(_onStatsChanged);
    previous?.dispose();
    if (mounted) setState(() {});
    try {
      final next = NativeSession.create();
      next.stats.addListener(_onStatsChanged);
      final gamepad = GamepadInput(
        (index, buttons, lt, rt, lx, ly, rx, ry) =>
            next.gamepad(index, buttons, lt, rt, lx, ly, rx, ry),
      )..start();
      if (!mounted) {
        next.dispose();
        gamepad.stop();
        return;
      }
      setState(() {
        _session = next;
        _gamepad = gamepad;
        _nativeError = null;
      });
      _startSession(next);
    } catch (e) {
      debugPrint('native session start failed: $e');
      if (mounted) {
        setState(() => _nativeError = 'The connection could not be started.');
      }
    }
  }

  /// Moves the stream to the next monitor and wraps around. A single monitor
  /// has nothing to cycle, so say that instead of clicking into nothing.
  void _cycleScreen() {
    final session = _session;
    if (session == null) return;
    final stats = session.stats.value;
    final displays = _orderedDisplays(stats);
    if (displays.length < 2) {
      ScaffoldMessenger.of(context).showSnackBar(
        const SnackBar(content: Text('Only one screen is connected')),
      );
      return;
    }
    final current = (stats['display_index'] as num?)?.toInt() ?? 0;
    final at = displays.indexWhere(
      (d) => (d['index'] as num).toInt() == current,
    );
    final next = displays[(at + 1) % displays.length];
    session.selectDisplay((next['index'] as num).toInt());
  }

  void _sendPointer(Offset normalized, int buttons) {
    if (buttons != 0 && _inputMode != InputMode.relative) {
      _lastClick = normalized;
    }
    if (_inputMode == InputMode.relative) {
      // Game mode moves by deltas, so this is a button transition only.
      _session?.pointerRelative(0, 0, buttons: buttons);
    } else {
      _session?.pointer(normalized.dx, normalized.dy, buttons: buttons);
    }
  }

  /// Maps a local position inside the video box to normalized host coordinates.
  Offset? _toNormalized(Offset local, Size box, Size image) {
    final p = _shownView.toNormalized(local, box, image);
    if (p != null && _inputMode == InputMode.touch && !_keyboardOpen) {
      _lastClick = p;
    }
    return p;
  }

  void _onPointerDown(PointerDownEvent event, Size box, Size image) {
    // Keep hardware keys pointed at the remote PC after a click on the picture.
    if (_desktop) _desktopFocus.requestFocus();
    // In draw mode a finger paints, and never reaches the remote pointer.
    if (_annotating) {
      _beginStroke(event.localPosition, box, image);
      return;
    }
    final began = _trackpad.add(event.pointer, event.localPosition);
    if (_trackpad.active) {
      // A second finger turns the touch into a trackpad, so the click the
      // first finger started must not stick on the host.
      if (began) {
        _relativeTravel = 0;
        if (_buttons != 0) {
          _buttons = 0;
          _sendPointer(_trackpad.centroid, 0);
        }
      }
      return;
    }
    if (_inputMode == InputMode.relative) {
      // Do not click on touch-down: a drag is the camera. A tap clicks on up.
      _relativeTravel = 0;
      return;
    }
    final p = _toNormalized(event.localPosition, box, image);
    if (p == null) return;
    if (_inputMode == InputMode.cursor && !_desktop) {
      // Cursor mode is a trackpad: a drag only moves the pointer and a tap
      // clicks on lift. Pressing on touch-down made every drag a held left
      // drag, which turns the camera in games like WoW.
      _relativeTravel = 0;
      return;
    }
    _buttons = _desktop ? _buttonsFromMask(event.buttons) : 1;
    if (_inputMode == InputMode.cursor) {
      _cursor = p;
      _sendPointer(_cursor, _buttons);
    } else {
      _sendPointer(p, _buttons);
    }
  }

  /// Desktop mouse buttons as the host's mask (1 left, 2 right, 4 middle).
  static int _buttonsFromMask(int mask) {
    var buttons = 0;
    if (mask & kPrimaryButton != 0) buttons |= 1;
    if (mask & kSecondaryButton != 0) buttons |= 2;
    if (mask & kMiddleMouseButton != 0) buttons |= 4;
    return buttons;
  }

  /// Hovering moves the remote cursor absolutely, so the host pointer follows
  /// the local one instead of waiting for a click.
  void _onPointerHover(PointerHoverEvent event, Size box, Size image) {
    if (!_desktop || _annotating) return;
    final session = _session;
    if (session == null) return;
    final p = _toNormalized(event.localPosition, box, image);
    if (p == null) return;
    _cursor = p;
    if (_inputMode == InputMode.relative) {
      if (event.delta == Offset.zero) return;
      session.pointerRelative(
        event.delta.dx * _mouseSensitivity,
        event.delta.dy * _mouseSensitivity,
        buttons: _buttons,
      );
      return;
    }
    _sendPointer(p, _buttons);
  }

  void _onPointerMove(PointerMoveEvent event, Size box, Size image) {
    if (_annotating) {
      _continueStroke(event.localPosition, box, image);
      return;
    }
    if (_trackpad.active) {
      final update = _trackpad.move(event.pointer, event.localPosition);
      if (update == null) return;
      if (update.pinching) {
        _applyPinch(update, box, image);
        return;
      }
      // Once zoomed, two fingers pan the visible part of the desktop instead
      // of scrolling the host; pinch back to 1x to get scrolling again.
      if (!_view.isIdentity) {
        _panView(update.pan, box, image);
        return;
      }
      if (update.isEmpty || _scrollLocked) return;
      final scroll = _inputMode == InputMode.touch ? _mouseSensitivity : 1.0;
      _session?.scrollBy(
        (update.horizontal * 120 * scroll).round(),
        (update.vertical * 120 * scroll).round(),
      );
      return;
    }
    if (_inputMode == InputMode.relative) {
      final delta = event.delta;
      if (delta == Offset.zero) return;
      _relativeTravel += delta.distance;
      _session?.pointerRelative(
        delta.dx * _mouseSensitivity,
        delta.dy * _mouseSensitivity,
        buttons: _buttons,
      );
      return;
    }
    if (_inputMode == InputMode.cursor && !_desktop && _buttons == 0) {
      // Trackpad move: pointer only, no button.
      _relativeTravel += event.delta.distance;
      _cursor = Offset(
        (_cursor.dx + event.delta.dx * _mouseSensitivity / box.width).clamp(
          0.0,
          1.0,
        ),
        (_cursor.dy + event.delta.dy * _mouseSensitivity / box.height).clamp(
          0.0,
          1.0,
        ),
      );
      _sendPointer(_cursor, 0);
      return;
    }
    if (_buttons == 0) return;
    if (_desktop) {
      // A drag on the picture is a remote drag, not a pan.
      final p = _toNormalized(event.localPosition, box, image);
      if (p != null) {
        _cursor = p;
        _sendPointer(p, _buttons);
      }
      return;
    }
    final p = _toNormalized(event.localPosition, box, image);
    if (p == null) return;
    if (_inputMode == InputMode.cursor) {
      final delta = Offset(
        event.delta.dx * _mouseSensitivity / box.width,
        event.delta.dy * _mouseSensitivity / box.height,
      );
      _cursor = Offset(
        (_cursor.dx + delta.dx).clamp(0.0, 1.0),
        (_cursor.dy + delta.dy).clamp(0.0, 1.0),
      );
      _sendPointer(_cursor, _buttons);
    } else {
      _sendPointer(p, _buttons);
    }
  }

  void _onPointerUp(PointerUpEvent event, Size box, Size image) {
    if (_annotating) {
      _endStroke(event.localPosition, box, image);
      return;
    }
    if (_trackpad.active) {
      final finished = _trackpad.remove(event.pointer);
      if (finished) {
        final tap = _trackpad.isTap;
        final at = _trackpad.centroid;
        _trackpad.reset();
        if (tap) _twoFingerTap(at, box, image);
      }
      return;
    }
    _trackpad.remove(event.pointer);
    if (_inputMode == InputMode.relative) {
      // A touch that barely moved is a click; a drag was looking around.
      if (_relativeTravel < 6 && _buttons == 0) {
        _session?.pointerRelative(0, 0, buttons: 1);
        _session?.pointerRelative(0, 0, buttons: 0);
      }
      _relativeTravel = 0;
      return;
    }
    if (_inputMode == InputMode.cursor && !_desktop && _buttons == 0) {
      if (_relativeTravel < 6) {
        _sendPointer(_cursor, 1);
        _sendPointer(_cursor, 0);
      }
      _relativeTravel = 0;
      return;
    }
    if (_buttons == 0) return;
    _buttons = 0;
    final p = _toNormalized(event.localPosition, box, image);
    if (_desktop || _inputMode == InputMode.cursor) {
      _sendPointer(_cursor, 0);
    } else if (p != null) {
      _sendPointer(p, 0);
    }
  }

  /// Applies one pinch step around the fingers' midpoint.
  void _applyPinch(TrackpadUpdate update, Size box, Size image) {
    if (box.isEmpty || image.isEmpty) return;
    var next = _view.zoomed(
      _view.scale * update.scale,
      focal: update.focal,
      box: box,
      image: image,
    );
    if (update.pan != Offset.zero) {
      next = next.pannedBy(update.pan, box, image);
    }
    if (next.scale == _view.scale && next.pan == _view.pan) return;
    setState(() => _view = next);
  }

  /// Moves the zoomed picture with the two-finger centroid.
  void _panView(Offset delta, Size box, Size image) {
    if (delta == Offset.zero) return;
    final next = _view.pannedBy(delta, box, image);
    if (next.pan == _view.pan) return;
    setState(() => _view = next);
  }

  void _resetZoom() {
    if (_view.isIdentity) return;
    setState(() => _view = const RemoteViewTransform());
  }

  Widget _zoomChip() {
    return Material(
      color: Colors.black.withValues(alpha: 0.55),
      borderRadius: BorderRadius.circular(16),
      child: InkWell(
        key: const Key('zoom-reset'),
        borderRadius: BorderRadius.circular(16),
        onTap: _resetZoom,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              const Icon(Icons.zoom_out_map, size: 15, color: Colors.white),
              const SizedBox(width: 6),
              Text(
                '${(_view.scale * 100).round()} %',
                style: const TextStyle(color: Colors.white, fontSize: 12),
              ),
            ],
          ),
        ),
      ),
    );
  }

  void _onScroll(PointerScrollEvent event) {
    if (_annotating || _scrollLocked) return;
    final dy = event.scrollDelta.dy;
    if (dy.abs() < 1) return;
    _session?.scrollBy(0, dy > 0 ? -120 : 120);
  }

  /// Two fingers that land and lift again without moving are a right click at
  /// their midpoint. Game mode has no absolute cursor, so it clicks in place.
  void _twoFingerTap(Offset local, Size box, Size image) {
    if (_inputMode == InputMode.relative) {
      _session?.pointerRelative(0, 0, buttons: 2);
      _session?.pointerRelative(0, 0, buttons: 0);
      return;
    }
    final p = _toNormalized(local, box, image);
    if (p == null) return;
    if (_inputMode == InputMode.cursor) _cursor = p;
    _buttons = 2;
    _sendPointer(p, 2);
    _buttons = 0;
    _sendPointer(p, 0);
  }

  /// Applies the current fps/quality pair on the host.
  void _applyQuality() {
    unawaited(_session?.matchDisplay(_fps));
    _sentKbps = _bitrateKbps;
    _session?.setQuality(fps: _fps, bitrateKbps: _bitrateKbps);
    final chosen = _chosenQuality;
    if (chosen != null && _onLan && chosen != _savedQuality) {
      _savedQuality = chosen;
      unawaited(QualityStore.save(chosen));
    }
    if (_codec != _appliedCodec) {
      _session?.setCodec(_codec);
      _appliedCodec = _codec;
    }
  }

  /// Points at the box the video is laid out in, so the mouse can line itself
  /// up with the letterboxed picture inside it.
  final GlobalKey _videoKey = GlobalKey();

  /// Size of the streamed picture, used to work out where the letterbox ends.
  Size? _streamSize;

  /// Stand-in when there is no session yet, so the builder always has a listenable.
  static final ValueNotifier<Size?> _noVideo = ValueNotifier(null);

  /// Where the mirrored picture really is on the phone: the video box minus the
  /// letterbox bars. The mouse is drawn there, on top of the remote pointer.
  Rect _pictureRect() {
    var area = Offset.zero & MediaQuery.sizeOf(context);
    final box = _videoKey.currentContext?.findRenderObject();
    if (box is RenderBox && box.hasSize) {
      area = box.localToGlobal(Offset.zero) & box.size;
    }
    final video = _streamSize;
    if (video == null || video.width <= 0 || video.height <= 0) return area;
    return _baseView.viewRect(area.size, video).shift(area.topLeft);
  }

  /// Body size of the mouse in its current state.
  Size _mouseBodySize(bool collapsed) =>
      collapsed ? VirtualMouse.puckSize : VirtualMouse.expandedSize;

  /// Size of the laid-out widget, which also holds the cursor overhang.
  Size _mouseLayoutSize(bool collapsed) =>
      collapsed ? VirtualMouse.puckSize : VirtualMouse.layoutSize;

  /// Top-left of the laid-out widget for a given body centre.
  Offset _mouseLayoutTopLeft(Offset centre, bool collapsed) {
    final body = _mouseBodySize(collapsed);
    final topLeft = centre - Offset(body.width / 2, body.height / 2);
    return collapsed ? topLeft : topLeft - VirtualMouse.bodyOffset;
  }

  /// Clamps the puck so the widget (cursor overhang included) stays on the
  /// picture.
  Offset _clampMouseCentre(
    Offset centre,
    Rect picture, {
    bool collapsed = false,
  }) {
    if (picture.width <= 0 || picture.height <= 0) return centre;
    if (!collapsed) {
      // Expanded: bound the arrow tip, not the widget, so the pointer can
      // reach every edge and corner. The body may hang off the picture,
      // like a real mouse.
      const body = VirtualMouse.expandedSize;
      final tipX = centre.dx - body.width / 2 + VirtualMouse.cursorOffset.dx;
      final tipY = centre.dy - body.height / 2 + VirtualMouse.cursorOffset.dy;
      return centre +
          Offset(
            _between(tipX, picture.left, picture.right) - tipX,
            _between(tipY, picture.top, picture.bottom) - tipY,
          );
    }
    final layout = _mouseLayoutSize(collapsed);
    final topLeft = _mouseLayoutTopLeft(centre, collapsed);
    final left = _between(
      topLeft.dx,
      picture.left,
      picture.right - layout.width,
    );
    final top = _between(
      topLeft.dy,
      picture.top,
      picture.bottom - layout.height,
    );
    final body = _mouseBodySize(collapsed);
    final bodyTopLeft =
        Offset(left, top) + (collapsed ? Offset.zero : VirtualMouse.bodyOffset);
    return bodyTopLeft + Offset(body.width / 2, body.height / 2);
  }

  double _between(double value, double low, double high) {
    if (high <= low) return (low + high) / 2;
    return value.clamp(low, high).toDouble();
  }

  /// The mouse's default home: docked against the right edge of the picture.
  Offset _defaultMouseCentre(Rect picture) {
    final body = _mouseBodySize(_mouseCollapsed);
    final x = picture.right - body.width / 2 - 16;
    return _clampMouseCentre(
      Offset(x, picture.center.dy),
      picture,
      collapsed: _mouseCollapsed,
    );
  }

  Offset _mouseCentreOr(Rect picture) {
    return _clampMouseCentre(
      _mouseCentre.value ?? _defaultMouseCentre(picture),
      picture,
      collapsed: _mouseCollapsed,
    );
  }

  /// Where the arrow tip sits for a given body centre.
  Offset _tipForCentre(Offset centre) {
    const body = VirtualMouse.expandedSize;
    return Offset(
      centre.dx - body.width / 2 + VirtualMouse.cursorOffset.dx,
      centre.dy - body.height / 2 + VirtualMouse.cursorOffset.dy,
    );
  }

  /// Updates the host pointer to the puck's arrow tip.
  void _syncMousePointer({bool send = false}) {
    final picture = _pictureRect();
    if (picture.width <= 0 || picture.height <= 0) return;
    final tip = _tipForCentre(_mouseCentreOr(picture));
    final p = Offset(
      ((tip.dx - picture.left) / picture.width).clamp(0.0, 1.0),
      ((tip.dy - picture.top) / picture.height).clamp(0.0, 1.0),
    );
    _cursor = p;
    if (send) _sendPointer(p, _buttons);
  }

  void _mouseDrag(Offset delta) {
    if (_mouseCollapsed) {
      // The folded bubble is just a handle: dragging it moves the widget but
      // never the PC pointer.
      final picture = _pictureRect();
      if (picture.width <= 0 || picture.height <= 0) return;
      final next = _clampMouseCentre(
        _mouseCentreOr(picture) + delta,
        picture,
        collapsed: true,
      );
      if (next != _mouseCentre.value) _mouseCentre.value = next;
      return;
    }
    // The on-screen mouse always moves the pointer, even in game mode: the
    // camera belongs to the joystick, and games with a free cursor (WoW)
    // need to aim clicks.
    final picture = _pictureRect();
    if (picture.width <= 0 || picture.height <= 0) return;
    _mouseDragging = true;
    _syncCursorHidden();
    final next = _clampMouseCentre(_mouseCentreOr(picture) + delta, picture);
    if (next != _mouseCentre.value) _mouseCentre.value = next;
    _syncMousePointer();
    _session?.pointer(_cursor.dx, _cursor.dy, buttons: _buttons);
    _updateMouseNudge();
  }

  /// The phone draws its own arrow instantly; the PC pointer baked into the
  /// video trails it by the stream latency, so it is hidden while the
  /// expanded on-screen mouse is in use.
  void _syncCursorHidden() {
    final hidden = _mouseOpen && !_mouseCollapsed;
    if (_cursorHiddenSent == hidden) return;
    final session = _session;
    if (session == null) return;
    _cursorHiddenSent = hidden;
    session.setCursorHidden(hidden);
  }

  void _mouseFingerDown(PointerDownEvent e) {
    _mouseFingers[e.pointer] = e.position;
    _edgeTimer ??= Timer.periodic(
      const Duration(milliseconds: 16),
      (_) => _edgeTick(),
    );
  }

  void _mouseFingerMove(PointerMoveEvent e) {
    if (_mouseFingers.containsKey(e.pointer)) {
      _mouseFingers[e.pointer] = e.position;
    }
  }

  void _mouseFingerUp(PointerEvent e) {
    _mouseFingers.remove(e.pointer);
    if (_mouseFingers.isEmpty) {
      _mouseDragging = false;
      _edgeTimer?.cancel();
      _edgeTimer = null;
    }
  }

  /// Width of the band along each screen edge where a held finger keeps the
  /// pointer moving.
  static const double _edgeBand = 56;

  /// Pointer speed (logical px per second) with the finger fully in the band.
  static const double _edgeSpeed = 1100;

  void _edgeTick() {
    if (!mounted || !_mouseDragging || _mouseCollapsed || !_mouseOpen) return;
    if (_mouseFingers.isEmpty) return;
    final media = MediaQuery.of(context);
    final screen = Offset.zero & media.size;
    // The navigation and status bars eat touches, so the band starts at the
    // usable area, not the glass edge.
    final usable = media.padding.deflateRect(screen);
    final finger = _mouseFingers.values.last;
    double push(double toLow, double toHigh) {
      if (toHigh < _edgeBand) return (1 - toHigh / _edgeBand).clamp(0.0, 1.0);
      if (toLow < _edgeBand) return -(1 - toLow / _edgeBand).clamp(0.0, 1.0);
      return 0;
    }

    final dir = Offset(
      push(finger.dx - usable.left, usable.right - finger.dx),
      push(finger.dy - usable.top, usable.bottom - finger.dy),
    );
    if (dir == Offset.zero) return;
    // 0.3 floor so entering the band always moves noticeably.
    double ramp(double v) =>
        v == 0 ? 0 : v.sign * (0.3 + 0.7 * v.abs()) * _edgeSpeed * 0.016;
    _mouseDrag(Offset(ramp(dir.dx), ramp(dir.dy)));
  }

  /// Slides the picture away from a screen edge when the expanded mouse would
  /// hang off it. Zero when the mouse fits.
  void _updateMouseNudge() {
    var next = Offset.zero;
    final box = _videoKey.currentContext?.findRenderObject();
    if (_mouseOpen && !_mouseCollapsed && box is RenderBox && box.hasSize) {
      final area = box.localToGlobal(Offset.zero) & box.size;
      final picture = _pictureRect();
      final centre = _mouseCentreOr(picture);
      final rect = _mouseLayoutTopLeft(centre, false) & _mouseLayoutSize(false);
      double fix(double lo, double hi, double min, double max) {
        if (hi > max) return max - hi;
        if (lo < min) return min - lo;
        return 0;
      }

      next = Offset(
        fix(rect.left, rect.right, area.left, area.right),
        fix(rect.top, rect.bottom, area.top, area.bottom),
      );
    }
    if (next != _mouseNudge) setState(() => _mouseNudge = next);
  }

  void _mouseButton(int mask, bool down) {
    _buttons = down ? (_buttons | mask) : (_buttons & ~mask);
    if (_mouseOpen && !_mouseCollapsed) _syncMousePointer();
    _sendPointer(_cursor, _buttons);
  }

  void _mouseScroll(int dy) {
    if (_scrollLocked) return;
    _session?.scrollBy(0, dy);
  }

  /// Rail button: show or hide the whole on-screen mouse.
  void _toggleMouse() {
    final open = !_mouseOpen;
    setState(() {
      _mouseOpen = open;
    });
    if (open && !_mouseCollapsed) _syncMousePointer(send: true);
    _syncCursorHidden();
    _updateMouseNudge();
  }

  /// Tap on the bubble: unfold the mouse and put the host pointer at its tip.
  void _expandMouse() {
    final picture = _pictureRect();
    if (picture.width > 0 && picture.height > 0) {
      // Grow around the bubble, then clamp the wider body onto the picture.
      _mouseCentre.value = _clampMouseCentre(_mouseCentreOr(picture), picture);
    }
    setState(() => _mouseCollapsed = false);
    _syncMousePointer(send: true);
    _syncCursorHidden();
    _updateMouseNudge();
  }

  /// Close button: fold back into the bubble without moving the host pointer.
  void _collapseMouse() {
    setState(() => _mouseCollapsed = true);
    _syncCursorHidden();
    _updateMouseNudge();
  }

  void _vkScroll(int dx, int dy) {
    if (_scrollLocked) return;
    if (dx == 0 && dy == 0) return;
    _session?.scrollBy(dx, dy);
  }

  Future<void> _openFiles(BuildContext context, FilesMode mode) async {
    final session = _session;
    if (session == null) return;
    await showGeneralDialog<void>(
      context: context,
      barrierDismissible: true,
      barrierLabel: mode == FilesMode.toPc ? 'Send to PC' : 'Files from PC',
      barrierColor: Colors.black54,
      transitionDuration: const Duration(milliseconds: 180),
      pageBuilder: (context, _, _) => Material(
        type: MaterialType.transparency,
        child: FilesSheet(session: session, mode: mode),
      ),
      transitionBuilder: (context, animation, _, child) => SlideTransition(
        position: Tween<Offset>(
          begin: const Offset(1, 0),
          end: Offset.zero,
        ).animate(animation),
        child: child,
      ),
    );
  }

  /// Remote shells live in their own screen: typing needs the whole view.
  Future<void> _openTerminal(BuildContext context) async {
    final s = _session;
    if (s == null) return;
    await Navigator.of(context).push(
      MaterialPageRoute(
        builder: (_) => TerminalPage(session: s),
        fullscreenDialog: true,
      ),
    );
  }

  Future<void> _openClipboard(BuildContext context) async {
    final session = _session;
    await showModalBottomSheet<void>(
      context: context,
      backgroundColor: PlanetTheme.surfaceHigh,
      isScrollControlled: true,
      builder: (context) {
        Uint8List? image;
        var imageLen = -1;
        var files = const <Map<String, dynamic>>[];
        var filesRev = -1;
        return StatefulBuilder(
          builder: (context, setSheetState) => SafeArea(
            child: SingleChildScrollView(
              padding: const EdgeInsets.all(16),
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  const Text(
                    'Clipboard',
                    style: TextStyle(fontWeight: FontWeight.w600),
                  ),
                  const SizedBox(height: 12),
                  if (session != null)
                    ValueListenableBuilder<Map<String, dynamic>>(
                      valueListenable: session.stats,
                      builder: (context, stats, _) {
                        final len =
                            (stats['clipboard_image_len'] as num?)?.toInt() ??
                            -1;
                        if (len != imageLen) {
                          imageLen = len;
                          image = len > 0 ? session.clipboardImage() : null;
                        }
                        final rev =
                            (stats['clipboard_files_rev'] as num?)?.toInt() ??
                            0;
                        if (rev != filesRev) {
                          filesRev = rev;
                          files = _parseFiles(session.clipboardFilesJson());
                        }
                        final text = stats['clipboard'] as String?;
                        final previewImage = image;
                        return Column(
                          mainAxisSize: MainAxisSize.min,
                          crossAxisAlignment: CrossAxisAlignment.stretch,
                          children: [
                            Container(
                              constraints: const BoxConstraints(maxHeight: 160),
                              padding: const EdgeInsets.all(12),
                              decoration: BoxDecoration(
                                color: Colors.white10,
                                borderRadius: BorderRadius.circular(12),
                              ),
                              child: SingleChildScrollView(
                                child: Text(
                                  (text == null || text.isEmpty)
                                      ? 'Nothing copied on the PC yet'
                                      : text,
                                  style: const TextStyle(fontSize: 12),
                                ),
                              ),
                            ),
                            if (previewImage != null) ...[
                              const SizedBox(height: 12),
                              ClipRRect(
                                borderRadius: BorderRadius.circular(12),
                                child: Image.memory(
                                  previewImage,
                                  height: 140,
                                  fit: BoxFit.contain,
                                  gaplessPlayback: true,
                                ),
                              ),
                            ],
                            if (files.isNotEmpty) ...[
                              const SizedBox(height: 12),
                              for (final file in files)
                                ListTile(
                                  dense: true,
                                  contentPadding: EdgeInsets.zero,
                                  leading: Icon(
                                    file['dir'] == true
                                        ? Icons.folder
                                        : Icons.insert_drive_file_outlined,
                                    color: file['dir'] == true
                                        ? Colors.amber.shade300
                                        : Colors.white70,
                                  ),
                                  title: Text(
                                    file['name'] as String? ?? 'file',
                                    maxLines: 1,
                                    overflow: TextOverflow.ellipsis,
                                  ),
                                  trailing: file['dir'] == true
                                      ? null
                                      : IconButton(
                                          icon: const Icon(
                                            Icons.download,
                                            size: 20,
                                          ),
                                          tooltip: 'Save on this phone',
                                          onPressed: () => _saveClipFile(
                                            context,
                                            session,
                                            file,
                                          ),
                                        ),
                                ),
                            ],
                          ],
                        );
                      },
                    ),
                  const SizedBox(height: 12),
                  FilledButton.icon(
                    onPressed: session == null
                        ? null
                        : () async {
                            final png = await _phoneClipboardImage();
                            if (png != null && png.isNotEmpty) {
                              session.setClipboardImage(png);
                              if (context.mounted) {
                                Navigator.of(context).pop();
                              }
                              return;
                            }
                            final data = await Clipboard.getData(
                              Clipboard.kTextPlain,
                            );
                            final text = data?.text;
                            if (text == null || text.isEmpty) return;
                            session.setClipboard(text);
                            if (context.mounted) Navigator.of(context).pop();
                          },
                    icon: const Icon(Icons.upload),
                    label: const Text('Send phone clipboard to PC'),
                  ),
                  const SizedBox(height: 8),
                  OutlinedButton.icon(
                    onPressed: session == null
                        ? null
                        : () async {
                            final png = session.clipboardImage();
                            if (png != null && png.isNotEmpty) {
                              await _copyImageToPhone(png);
                            } else {
                              final text =
                                  session.stats.value['clipboard'] as String?;
                              if (text == null || text.isEmpty) return;
                              await Clipboard.setData(
                                ClipboardData(text: text),
                              );
                            }
                            if (context.mounted) Navigator.of(context).pop();
                          },
                    icon: const Icon(Icons.download),
                    label: const Text('Copy PC clipboard to phone'),
                  ),
                ],
              ),
            ),
          ),
        );
      },
    );
  }

  List<Map<String, dynamic>> _parseFiles(String raw) {
    try {
      final list = jsonDecode(raw);
      if (list is! List) return const [];
      return list
          .whereType<Map>()
          .map((e) => Map<String, dynamic>.from(e))
          .toList();
    } catch (e) {
      debugPrint('clipboard files parse failed: $e');
      return const [];
    }
  }

  Future<void> _saveClipFile(
    BuildContext context,
    NativeSession session,
    Map<String, dynamic> file,
  ) async {
    final path = file['path'] as String? ?? '';
    final name = file['name'] as String? ?? 'file';
    if (path.isEmpty) return;
    try {
      final dir = await HostFiles.downloadDir();
      final target = File('${dir.path}${Platform.pathSeparator}$name');
      await HostFiles(
        session,
      ).download(path, target, size: (file['size'] as num?)?.toInt() ?? 0);
      if (!context.mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(
          content: Text('Saved $name'),
          duration: const Duration(seconds: 2),
        ),
      );
    } catch (e) {
      if (!context.mounted) return;
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(SnackBar(content: Text('Save failed: $e')));
    }
  }

  Future<void> _openDisplaySettings(BuildContext context) async {
    await showModalBottomSheet<void>(
      context: context,
      backgroundColor: PlanetTheme.surfaceHigh,
      isScrollControlled: true,
      constraints: BoxConstraints(
        maxHeight: MediaQuery.of(context).size.height * 0.9,
      ),
      builder: (context) => StatefulBuilder(
        builder: (context, setSheetState) => SafeArea(
          child: SingleChildScrollView(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                const Padding(
                  padding: EdgeInsets.symmetric(vertical: 12),
                  child: Text(
                    'Display',
                    style: TextStyle(fontWeight: FontWeight.w600),
                  ),
                ),
                ListTile(
                  title: const Text('Frame rate'),
                  trailing: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      IconButton(
                        icon: const Icon(Icons.keyboard_arrow_down),
                        onPressed: () {
                          final i = kFrameRates.indexOf(_fps);
                          _fpsChosen = true;
                          setSheetState(() {
                            _fps =
                                kFrameRates[(i - 1).clamp(
                                  0,
                                  kFrameRates.length - 1,
                                )];
                          });
                          setState(() {});
                          _applyQuality();
                        },
                      ),
                      Text('$_fps FPS'),
                      IconButton(
                        icon: const Icon(Icons.keyboard_arrow_up),
                        onPressed: () {
                          final i = kFrameRates.indexOf(_fps);
                          _fpsChosen = true;
                          setSheetState(() {
                            _fps =
                                kFrameRates[(i + 1).clamp(
                                  0,
                                  kFrameRates.length - 1,
                                )];
                          });
                          setState(() {});
                          _applyQuality();
                        },
                      ),
                    ],
                  ),
                ),
                ListTile(
                  title: const Text('Image quality'),
                  trailing: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      IconButton(
                        icon: const Icon(Icons.keyboard_arrow_down),
                        onPressed: () {
                          final i = QualityPreset.values.indexOf(_preset);
                          setSheetState(() {
                            _customBitrateKbps = null;
                            _preset =
                                QualityPreset.values[(i - 1).clamp(
                                  0,
                                  QualityPreset.values.length - 1,
                                )];
                          });
                          setState(() {});
                          _applyQuality();
                        },
                      ),
                      Text(_preset.label),
                      IconButton(
                        icon: const Icon(Icons.keyboard_arrow_up),
                        onPressed: () {
                          final i = QualityPreset.values.indexOf(_preset);
                          setSheetState(() {
                            _customBitrateKbps = null;
                            _preset =
                                QualityPreset.values[(i + 1).clamp(
                                  0,
                                  QualityPreset.values.length - 1,
                                )];
                          });
                          setState(() {});
                          _applyQuality();
                        },
                      ),
                    ],
                  ),
                ),
                ListTile(
                  title: const Text('Custom bitrate'),
                  subtitle: Text(
                    _customBitrateKbps == null
                        ? 'Follows image quality · ${bitrateLabel(_bitrateKbps)}'
                        : 'Overrides image quality',
                  ),
                  trailing: _customBitrateKbps == null
                      ? null
                      : TextButton(
                          onPressed: () {
                            setSheetState(() => _customBitrateKbps = null);
                            setState(() {});
                            _applyQuality();
                          },
                          child: const Text('Auto'),
                        ),
                ),
                Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 16),
                  child: Row(
                    children: [
                      Expanded(
                        child: Slider(
                          value: _bitrateKbps.toDouble(),
                          min: kMinBitrateKbps.toDouble(),
                          max: kMaxBitrateKbps.toDouble(),
                          divisions:
                              (kMaxBitrateKbps - kMinBitrateKbps) ~/
                              kBitrateStepKbps,
                          label: bitrateLabel(_bitrateKbps),
                          onChanged: (value) {
                            final kbps = snapBitrateKbps(value);
                            setSheetState(() => _customBitrateKbps = kbps);
                            setState(() {});
                          },
                          // One CaptureUpdate per drag, not one per tick.
                          onChangeEnd: (_) => _applyQuality(),
                        ),
                      ),
                      SizedBox(
                        width: 76,
                        child: Text(
                          bitrateLabel(_bitrateKbps),
                          textAlign: TextAlign.end,
                        ),
                      ),
                    ],
                  ),
                ),
                ListTile(
                  title: const Text('Video codec'),
                  subtitle: const Text(
                    'HEVC saves bandwidth; the host falls back to H.264',
                  ),
                  trailing: TextButton(
                    onPressed: () {
                      final i = kVideoCodecs.indexOf(_codec);
                      setSheetState(() {
                        _codec = kVideoCodecs[(i + 1) % kVideoCodecs.length];
                      });
                      setState(() {});
                      _applyQuality();
                    },
                    child: Text(videoCodecLabel(_codec)),
                  ),
                ),
                if (_session != null)
                  ValueListenableBuilder<Map<String, dynamic>>(
                    valueListenable: _session!.stats,
                    builder: (context, stats, _) {
                      final supported = stats['virtual_supported'] == true;
                      final active = stats['virtual_active'] == true;
                      final error = stats['virtual_error'] as String? ?? '';
                      return ListTile(
                        title: const Text('Match my screen'),
                        subtitle: Text(
                          !supported
                              ? 'Install the virtual display driver on the PC'
                              : active
                              ? 'The PC is using a virtual monitor at this '
                                    'screen\'s resolution'
                              : error.isNotEmpty
                              ? error
                              : 'Create a virtual monitor at this screen\'s '
                                    'resolution and refresh rate',
                        ),
                        trailing: Switch(
                          value: _virtualDisplayEnabled,
                          onChanged: supported
                              ? (value) {
                                  setSheetState(
                                    () => _virtualDisplayEnabled = value,
                                  );
                                  setState(() {});
                                  _applyVirtualDisplay();
                                }
                              : null,
                        ),
                      );
                    },
                  ),
                if (_session != null)
                  ValueListenableBuilder<Map<String, dynamic>>(
                    valueListenable: _session!.stats,
                    builder: (context, stats, _) {
                      final supported = stats['mic_supported'] == true;
                      final ready = stats['mic_ready'] == true;
                      final error = stats['mic_error'] as String? ?? '';
                      return ListTile(
                        title: const Text('Phone microphone'),
                        subtitle: Text(
                          !supported
                              ? 'Update PlanetDesk on the PC to use this'
                              : _micNote.isNotEmpty
                              ? _micNote
                              : error.isNotEmpty
                              ? error
                              : _micOn && ready
                              ? 'PC apps hear you through "CABLE Output"'
                              : 'Talk into the phone, the PC hears it as a '
                                    'mic (needs VB-CABLE on the PC)',
                        ),
                        trailing: Switch(
                          value: _micOn,
                          onChanged: supported
                              ? (value) async {
                                  await _setMic(value);
                                  setSheetState(() {});
                                }
                              : null,
                        ),
                      );
                    },
                  ),
                if (_session != null)
                  ValueListenableBuilder<Map<String, dynamic>>(
                    valueListenable: _session!.stats,
                    builder: (context, stats, _) {
                      final displays = _orderedDisplays(stats);
                      if (displays.length < 2) return const SizedBox.shrink();
                      final current =
                          (stats['display_index'] as num?)?.toInt() ?? 0;
                      return Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          const Divider(height: 8),
                          const Padding(
                            padding: EdgeInsets.fromLTRB(16, 8, 16, 4),
                            child: Text(
                              'Monitor shown on this tablet',
                              style: TextStyle(fontWeight: FontWeight.w600),
                            ),
                          ),
                          ...displays.map(
                            (d) => ListTile(
                              dense: true,
                              leading: Icon(
                                (d['index'] as num).toInt() == current
                                    ? Icons.radio_button_checked
                                    : Icons.radio_button_unchecked,
                                size: 20,
                              ),
                              title: Text(
                                'Monitor ${_monitorNumber(stats, (d['index'] as num).toInt())}',
                              ),
                              subtitle: Text(_displaySubtitle(d)),
                              onTap: () {
                                _session?.selectDisplay(
                                  (d['index'] as num).toInt(),
                                );
                                setSheetState(() {});
                              },
                            ),
                          ),
                        ],
                      );
                    },
                  ),
                if (_session != null)
                  WindowPicker(
                    stats: _session!.stats,
                    loadWindows: () => _session?.windows() ?? const [],
                    onRefresh: () => _session?.refreshWindows(),
                    onSelect: (id) => _session?.selectWindow(id),
                  ),
                const SizedBox(height: 12),
              ],
            ),
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    // On Android the session's video is a native layer behind Flutter, so the
    // scaffold must not paint black over it. Other platforms keep the old
    // opaque backdrop. The Activity window itself is black.
    final transparent = defaultTargetPlatform == TargetPlatform.android;
    return Scaffold(
      backgroundColor: transparent ? Colors.transparent : Colors.black,
      resizeToAvoidBottomInset: false,
      body: _withKeyboard(_body()),
    );
  }

  /// Keyboard layout: when typing, the session (picture, rail, overlays) is
  /// laid out in the space left above a thin tab strip that sits right on top
  /// of the phone keyboard. Nothing covers the picture and nothing slides, the
  /// native layer just follows the new picture rect like any other resize.
  Widget _withKeyboard(Widget session) {
    // Always the same Column so toggling the keyboard never rebuilds the
    // session subtree (that would tear down the native video).
    final open = _keyboardOpen && !_desktop;
    final ime = MediaQuery.viewInsetsOf(context).bottom;
    // The phone keyboard was dismissed (back gesture or its own hide key):
    // leave keyboard mode too, so the key strip does not linger on screen.
    final imeClosed = open && _lastImeInset > 0 && ime == 0;
    _lastImeInset = open ? ime : 0;
    if (imeClosed) {
      // Some keyboards report a zero inset for a frame while animating or
      // switching, so only leave once it has stayed closed for a moment.
      _imeCloseTimer?.cancel();
      _imeCloseTimer = Timer(const Duration(milliseconds: 400), () {
        if (!mounted || !_keyboardOpen || _lastImeInset != 0) return;
        // Keys/Keybinds tabs hide the phone keyboard on purpose.
        if (_keyboardTab != 0) return;
        if (View.of(context).viewInsets.bottom > 0) return;
        _setKeyboardOpen(false);
      });
    }
    if (open) {
      final before = _typingBox;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!mounted || !_keyboardOpen) return;
        final render = _videoKey.currentContext?.findRenderObject();
        if (render is RenderBox && render.hasSize && render.size != before) {
          setState(() {});
        }
      });
    }
    return Column(
      children: [
        Expanded(
          child: MediaQuery.removePadding(
            context: context,
            removeBottom: open,
            child: session,
          ),
        ),
        if (open)
          SafeArea(
            top: false,
            bottom: ime == 0,
            child: KeyboardSheet(
              onKey: (scancode, down) => _session?.key(scancode, down: down),
              onClose: () => _setKeyboardOpen(false),
              onTabChanged: (tab) => _keyboardTab = tab,
            ),
          ),
        if (open) SizedBox(height: ime),
      ],
    );
  }

  Widget _body() {
    return LayoutBuilder(
      builder: (context, constraints) {
        final landscape = constraints.maxWidth > constraints.maxHeight;
        return _layout(landscape);
      },
    );
  }

  /// Places the on-screen mouse. The puck owns its own position (remembered in
  /// [_mouseCentre]); the host pointer is derived from the arrow tip.
  Widget _mouseOverlay() {
    return ValueListenableBuilder<Size?>(
      valueListenable: _session?.videoSize ?? _noVideo,
      builder: (context, videoSize, _) {
        _streamSize = videoSize;
        return ValueListenableBuilder<Offset?>(
          valueListenable: _mouseCentre,
          builder: (context, stored, _) {
            final picture = _pictureRect();
            final centre = _clampMouseCentre(
              stored ?? _defaultMouseCentre(picture),
              picture,
              collapsed: _mouseCollapsed,
            );
            final topLeft =
                _mouseLayoutTopLeft(centre, _mouseCollapsed) +
                (_mouseCollapsed ? Offset.zero : _mouseNudge);
            return Positioned(
              left: topLeft.dx,
              top: topLeft.dy,
              child: Listener(
                onPointerDown: _mouseFingerDown,
                onPointerMove: _mouseFingerMove,
                onPointerUp: _mouseFingerUp,
                onPointerCancel: _mouseFingerUp,
                child: VirtualMouse(
                  expanded: !_mouseCollapsed,
                  onExpand: _expandMouse,
                  onCollapse: _collapseMouse,
                  onDrag: _mouseDrag,
                  onDragStart: () {},
                  onDragEnd: () {},
                  onButton: _mouseButton,
                  onScroll: _mouseScroll,
                ),
              ),
            );
          },
        );
      },
    );
  }

  /// Video and rail never overlap: the rail lives in the space
  /// the letterboxed desktop leaves free (right edge in landscape, under the
  /// picture in portrait), so no control ever hides part of the remote screen.
  /// Width the rail occupies in landscape. The keyboard and the panel stop
  /// short of it so no control is ever buried under an overlay.

  /// The phone keyboard no longer shrinks the picture (that made typed text
  /// unreadable) and the picture is not moved either: sliding the native
  /// video layer while the keyboard animates left the screen black on some
  /// tablets. The keyboard simply overlays the bottom of the picture.
  Widget _liftForTyping(Widget content) => content;

  Widget _layout(bool landscape) {
    final video = KeyedSubtree(
      // The on-screen mouse measures this box so it sits on the real pointer.
      key: _videoKey,
      child: Focus(
        focusNode: _desktopFocus,
        autofocus: _desktop,
        onKeyEvent: _onDesktopKeyEvent,
        child: _VideoSurface(
          session: _session,
          error: _nativeError,
          onPassword: _retryWithPassword,
          timedOut: _connectTimedOut,
          onRetry: _restartSession,
          view: _shownView,
          onDown: _onPointerDown,
          onMove: _onPointerMove,
          onHover: _onPointerHover,
          onUp: _onPointerUp,
          onScroll: _onScroll,
          annotating: _annotating,
          strokes: _strokes,
          strokeRev: _strokeRev,
          failure: _videoFailure,
        ),
      ),
    );
    final rail = _Rail(
      axis: landscape ? Axis.vertical : Axis.horizontal,
      panelOpen: _panelOpen,
      annotating: _annotating,
      onAnnotate: _toggleAnnotate,
      onPanel: () => setState(() => _panelOpen = !_panelOpen),
      onKeyboard: () => _setKeyboardOpen(!_keyboardOpen),
      onMouse: _toggleMouse,
      mouseActive: _mouseOpen,
      keyboardActive: _keyboardOpen,
      onVirtualControls: () => _setVirtualControls(!_vkEnabled),
      virtualControls: _vkEnabled,
      touchTools: !_desktop,
      onShowDesktop: () => _session?.system(SystemAction.showDesktop),
      onTaskView: _taskView,
    );
    // The desktop shell drops the mobile rail entirely: every quick action
    // lives in the Control center popup and the top bar instead.
    final content = _desktop
        ? Column(
            children: [
              if (!_desktopFullscreen) const SizedBox(height: 52),
              Expanded(child: _liftForTyping(video)),
            ],
          )
        : landscape
        ? Row(
            children: [
              Expanded(child: _liftForTyping(video)),
              // Typing gives the whole width to the picture;
              // the keyboard strip has its own close button.
              if (!_keyboardOpen)
                SafeArea(
                  left: false,
                  child: Padding(
                    padding: const EdgeInsets.all(8),
                    child: Column(
                      children: [
                        if (_session != null) LinkMeter(stats: _session!.stats),
                        Expanded(child: rail),
                      ],
                    ),
                  ),
                ),
            ],
          )
        : Column(
            children: [
              // Room for the status bar and the stats chip above the picture.
              SafeArea(
                bottom: false,
                child: SizedBox(
                  height: 56,
                  child: Align(
                    alignment: Alignment.centerRight,
                    child: Padding(
                      padding: const EdgeInsets.only(right: 12),
                      child: _session == null
                          ? null
                          : LinkMeter(
                              stats: _session!.stats,
                              axis: Axis.horizontal,
                            ),
                    ),
                  ),
                ),
              ),
              Expanded(child: _liftForTyping(video)),
              SafeArea(
                top: false,
                child: Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 8,
                    vertical: 12,
                  ),
                  child: rail,
                ),
              ),
            ],
          );

    return Stack(
      children: [
        Positioned.fill(child: content),

        // Draw mode: a small clear button over the top-left of the picture.
        if (_annotating)
          Positioned(
            left: 12,
            top: _desktop && !_desktopFullscreen ? 64 : 12,
            child: SafeArea(
              child: Material(
                color: Colors.black.withValues(alpha: 0.55),
                borderRadius: BorderRadius.circular(18),
                child: InkWell(
                  borderRadius: BorderRadius.circular(18),
                  onTap: _clearAnnotations,
                  child: const Padding(
                    padding: EdgeInsets.symmetric(horizontal: 14, vertical: 8),
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Icon(
                          Icons.delete_outline,
                          size: 18,
                          color: Colors.white,
                        ),
                        SizedBox(width: 6),
                        Text(
                          'Effacer',
                          style: TextStyle(color: Colors.white, fontSize: 13),
                        ),
                      ],
                    ),
                  ),
                ),
              ),
            ),
          ),

        // Zoom readout and host lock keys, centred above the picture so they
        // do not collide with the draw button on the left.
        Positioned(
          top: _desktop && !_desktopFullscreen ? 52 : 0,
          left: 0,
          right: 0,
          child: SafeArea(
            child: Padding(
              padding: const EdgeInsets.only(top: 8),
              child: Center(
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [if (!_view.isIdentity) _zoomChip()],
                ),
              ),
            ),
          ),
        ),

        if (_vkEnabled && !_desktop)
          Positioned.fill(
            child: VirtualControlsLayer(
              onKey: (scancode, down) => _session?.key(scancode, down: down),
              onMouseButton: _mouseButton,
              onScroll: _vkScroll,
              onPad: (index, buttons, lt, rt, lx, ly, rx, ry) =>
                  _session?.gamepad(index, buttons, lt, rt, lx, ly, rx, ry),
            ),
          ),

        // Keyboard first, panel second: the panel must stay reachable while the
        // keyboard is open, and the keyboard stops short of the rail so the rail
        // buttons (its only way out on a short landscape screen) stay tappable.
        // Phone keyboard by default, with tabs for the keys it cannot send and
        // for the virtual-key layout.
        // Desktop shell only: the mobile layout puts the sheet under the
        // session instead (see _withKeyboard).
        if (_keyboardOpen && _desktop)
          Positioned(
            left: 0,
            right: 0,
            bottom: 0,
            child: KeyboardSheet(
              onKey: (scancode, down) => _session?.key(scancode, down: down),
              onClose: () => _setKeyboardOpen(false),
            ),
          ),

        if (_mouseOpen && !_desktop) _mouseOverlay(),

        if (_panelOpen)
          Positioned(
            top: 0,
            right: 0,
            bottom: 0,
            width: 380,
            child: ValueListenableBuilder<Map<String, dynamic>>(
              valueListenable: _session!.stats,
              builder: (context, stats, _) => _Panel(
                link: _session!.stats,
                quality: _qualityLabel,
                inputMode: _inputMode,
                onClose: () => setState(() => _panelOpen = false),
                onQuit: () => Navigator.of(context).pop(),
                onScreen: _cycleScreen,
                soundOn: _soundOn,
                onSound: _toggleSound,
                onInputMode: (m) => setState(() => _inputMode = m),
                mouseSensitivity: _mouseSensitivity,
                onMouseSensitivity: _setMouseSensitivity,
                scrollLocked: _scrollLocked,
                onScrollLocked: (v) => setState(() => _scrollLocked = v),
                privacyScreen: _privacyScreen,
                onPrivacyScreen: _togglePrivacyScreen,
                onShortcuts: () => _openShortcuts(context),
                powerTimer: _scheduleLabel(stats),
                onPowerTimer: () => _openPowerTimer(context),
                onClipboard: () => _openClipboard(context),
                onTerminal: () => _openTerminal(context),
                onFilesFromPc: () => _openFiles(context, FilesMode.fromPc),
                onFilesToPc: () => _openFiles(context, FilesMode.toPc),
                onDisplay: () => _openDisplaySettings(context),
                fps: _fps,
                codec: _codec,
                monitor: _monitorLabel(stats),
              ),
            ),
          ),

        // Desktop chrome sits last so it stays above the picture and any
        // mobile overlay that a resize may have left behind.
        if (_desktop && _showStatsOverlay && _session != null)
          Positioned(
            left: 16,
            bottom: 16,
            child: _DesktopStatsOverlay(
              stats: _session!.stats,
              strings: PdStrings.of(context),
            ),
          ),

        if (_desktop && _controlCenterOpen)
          Positioned(top: 56, right: 12, child: _controlCenter(context)),

        if (_desktop && _desktopFullscreen)
          Positioned(top: 12, right: 12, child: _fullscreenChrome(context)),

        if (_desktop && !_desktopFullscreen)
          Positioned(top: 0, left: 0, right: 0, child: _desktopBar(context)),
        if (_session != null) Positioned.fill(child: _controlOverlays(context)),
      ],
    );
  }

  // ---------------------------------------------------------------- desktop

  /// Top bar of the desktop session: who we are connected to, the host's
  /// monitors, a live stats chip and the Control center toggle.
  Widget _desktopBar(BuildContext context) {
    final s = PdStrings.of(context);
    final device = widget.device;
    return Container(
      height: 52,
      decoration: const BoxDecoration(
        color: Color(0xF20B0D12),
        border: Border(bottom: BorderSide(color: Color(0x1FFFFFFF))),
      ),
      child: LayoutBuilder(
        builder: (context, constraints) {
          // Narrow windows drop the chip labels instead of overflowing.
          final compact = constraints.maxWidth < 940;
          return Row(
            children: [
              const SizedBox(width: 6),
              IconButton(
                tooltip: s.back,
                icon: const Icon(Icons.arrow_back, size: 20),
                onPressed: () => Navigator.of(context).maybePop(),
              ),
              ConstrainedBox(
                constraints: BoxConstraints(maxWidth: compact ? 110 : 190),
                child: Column(
                  mainAxisAlignment: MainAxisAlignment.center,
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      device.name,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        fontSize: 14,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                    Text(
                      _session == null ? s.connecting : s.connected,
                      style: const TextStyle(
                        fontSize: 11,
                        color: Colors.white54,
                      ),
                    ),
                  ],
                ),
              ),
              SizedBox(width: compact ? 8 : 18),
              Expanded(
                child: _session == null
                    ? const SizedBox.shrink()
                    : ValueListenableBuilder<Map<String, dynamic>>(
                        valueListenable: _session!.stats,
                        builder: (context, stats, _) {
                          final displays = _displaysOf(stats);
                          final active =
                              (stats['display_index'] as num?)?.toInt() ?? 0;
                          if (displays.isEmpty) {
                            return Align(
                              alignment: Alignment.centerLeft,
                              child: _monitorTab(
                                label: s.noMonitor,
                                active: true,
                                onTap: null,
                              ),
                            );
                          }
                          return SingleChildScrollView(
                            scrollDirection: Axis.horizontal,
                            child: Row(
                              children: [
                                for (final d in displays)
                                  Padding(
                                    padding: const EdgeInsets.only(right: 6),
                                    child: _monitorTab(
                                      label: s.monitorTab(
                                        _monitorNumber(
                                              stats,
                                              (d['index'] as num?)?.toInt() ??
                                                  0,
                                            ) -
                                            1,
                                      ),
                                      active:
                                          ((d['index'] as num?)?.toInt() ??
                                              0) ==
                                          active,
                                      onTap: () => _session?.selectDisplay(
                                        (d['index'] as num?)?.toInt() ?? 0,
                                      ),
                                    ),
                                  ),
                                if (stats['virtual_supported'] == true &&
                                    !_virtualDisplayEnabled)
                                  _monitorTab(
                                    label: s.addMonitor,
                                    active: false,
                                    icon: Icons.add,
                                    onTap: _addVirtualDisplay,
                                  ),
                              ],
                            ),
                          );
                        },
                      ),
              ),
              if (_session != null)
                ValueListenableBuilder<Map<String, dynamic>>(
                  valueListenable: _session!.stats,
                  builder: (context, stats, _) {
                    if (stats['view_only'] != true) {
                      return const SizedBox.shrink();
                    }
                    final pending = stats['control_pending'] == true;
                    return Padding(
                      padding: const EdgeInsets.only(right: 6),
                      child: _barChip(
                        icon: Icons.visibility_off_outlined,
                        label: compact
                            ? s.viewOnly
                            : pending
                            ? s.controlRequested
                            : '${s.viewOnly} · ${s.requestControl}',
                        active: true,
                        accent: const Color(0xFFFFB74D),
                        onTap: pending ? () {} : _requestControl,
                      ),
                    );
                  },
                ),
              if (_session != null)
                ValueListenableBuilder<Map<String, dynamic>>(
                  valueListenable: _session!.stats,
                  builder: (context, stats, _) {
                    final fps = (stats['fps'] as num?)?.toInt() ?? _fps;
                    final kbps =
                        (stats['kbps'] as num?)?.toInt() ?? _bitrateKbps;
                    return _barChip(
                      icon: Icons.speed,
                      label: compact
                          ? s.fps(fps)
                          : '${s.fps(fps)} · ${s.kbps(kbps)}',
                      active: _showStatsOverlay,
                      onTap: () => setState(
                        () => _showStatsOverlay = !_showStatsOverlay,
                      ),
                    );
                  },
                ),
              const SizedBox(width: 6),
              if (_recording) ...[
                const SizedBox(width: 6),
                _barChip(
                  icon: Icons.stop_circle_outlined,
                  label: compact ? '' : 'Recording',
                  active: true,
                  accent: const Color(0xFFFF5252),
                  onTap: () => _toggleRecording(false),
                ),
              ],
              _barChip(
                icon: _desktopFullscreen
                    ? Icons.fullscreen_exit
                    : Icons.fullscreen,
                label: compact
                    ? ''
                    : (_desktopFullscreen ? s.exitFullscreen : s.fullscreen),
                active: _desktopFullscreen,
                onTap: () =>
                    setState(() => _desktopFullscreen = !_desktopFullscreen),
              ),
              const SizedBox(width: 6),
              _barChip(
                icon: Icons.tune,
                label: compact ? '' : s.controlCenter,
                active: _controlCenterOpen,
                onTap: () =>
                    setState(() => _controlCenterOpen = !_controlCenterOpen),
              ),
              const SizedBox(width: 8),
            ],
          );
        },
      ),
    );
  }

  /// Fullscreen hides the bar, so a small floating pair of buttons keeps the
  /// session escapable.
  Widget _fullscreenChrome(BuildContext context) {
    final s = PdStrings.of(context);
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        _barChip(
          icon: Icons.tune,
          label: s.controlCenter,
          active: _controlCenterOpen,
          onTap: () => setState(() => _controlCenterOpen = !_controlCenterOpen),
        ),
        const SizedBox(width: 6),
        _barChip(
          icon: Icons.fullscreen_exit,
          label: s.exitFullscreen,
          active: false,
          onTap: () => setState(() => _desktopFullscreen = false),
        ),
      ],
    );
  }

  Widget _monitorTab({
    required String label,
    required bool active,
    VoidCallback? onTap,
    IconData? icon,
  }) {
    return Material(
      color: active ? const Color(0xFF1B3A5C) : Colors.white10,
      borderRadius: BorderRadius.circular(8),
      child: InkWell(
        borderRadius: BorderRadius.circular(8),
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (icon != null) ...[
                Icon(icon, size: 14, color: Colors.white70),
                const SizedBox(width: 4),
              ],
              Text(
                label,
                style: TextStyle(
                  fontSize: 12,
                  color: active ? Colors.white : Colors.white70,
                  fontWeight: active ? FontWeight.w600 : FontWeight.w400,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _barChip({
    required IconData icon,
    required String label,
    required bool active,
    required VoidCallback onTap,
    Color? accent,
  }) {
    final tint = accent ?? const Color(0xFF2E7DF7);
    final foreground = accent ?? const Color(0xFF8AB4F8);
    return Material(
      color: active ? tint.withValues(alpha: 0.22) : Colors.white10,
      borderRadius: BorderRadius.circular(8),
      child: InkWell(
        borderRadius: BorderRadius.circular(8),
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(icon, size: 15, color: active ? foreground : Colors.white70),
              if (label.isNotEmpty) ...[
                const SizedBox(width: 6),
                Text(
                  label,
                  style: TextStyle(
                    fontSize: 12,
                    color: active ? Colors.white : Colors.white70,
                  ),
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }

  List<Map<String, dynamic>> _displaysOf(Map<String, dynamic> stats) =>
      _orderedDisplays(stats);

  void _addVirtualDisplay() {
    setState(() => _virtualDisplayEnabled = true);
    _applyVirtualDisplay();
  }

  /// Sends Ctrl+Alt+Del with the same scancode path as the rest of the session.
  void _ctrlAltDel() {
    final session = _session;
    if (session == null) return;
    const ctrl = 0x1D;
    const alt = 0x38;
    const del = 0x53;
    session.key(ctrl, down: true);
    session.key(alt, down: true);
    session.key(del, down: true);
    session.key(del, down: false);
    session.key(alt, down: false);
    session.key(ctrl, down: false);
  }

  void _requestControl() {
    final session = _session;
    if (session == null) return;
    session.requestControl();
    session.refreshStats();
  }

  void _respondControl(int requestId, bool accept) {
    final session = _session;
    if (session == null) return;
    session.respondControl(requestId, accept: accept);
    session.refreshStats();
  }

  void _clearControlMessage() {
    final session = _session;
    if (session == null) return;
    session.clearControlMessage();
    session.refreshStats();
  }

  /// View-only badge, handover prompt and control result toast. Kept above the
  /// stream on every layout: phone, desktop window and desktop fullscreen.
  Widget _controlOverlays(BuildContext context) {
    final session = _session;
    if (session == null) return const SizedBox.shrink();
    final s = PdStrings.of(context);
    return ValueListenableBuilder<Map<String, dynamic>>(
      valueListenable: session.stats,
      builder: (context, stats, _) {
        final viewOnly = stats['view_only'] == true;
        final handedOver = stats['handed_over'] == true;
        final pending = stats['control_pending'] == true;
        final requestId = (stats['control_request_id'] as num?)?.toInt() ?? 0;
        final requester = (stats['control_request'] as String?) ?? '';
        final message = (stats['control_message'] as String?) ?? '';
        final desktopBar = _desktop && !_desktopFullscreen;
        final barTop = desktopBar ? 60.0 : 10.0;
        final badgeTop = _desktop && _desktopFullscreen ? 56.0 : 10.0;
        return SafeArea(
          child: Stack(
            children: [
              if (viewOnly && !handedOver && (!_desktop || _desktopFullscreen))
                Positioned(
                  top: badgeTop,
                  right: 12,
                  child: _viewOnlyBadge(s, pending),
                ),
              if (requestId > 0)
                Positioned(
                  top: barTop,
                  left: 12,
                  right: 12,
                  child: Center(child: _controlPrompt(s, requestId, requester)),
                ),
              if (message.isNotEmpty)
                Positioned(
                  top: viewOnly && !_desktop ? barTop + 52 : barTop,
                  left: 12,
                  right: 12,
                  child: Center(child: _controlMessageCard(message)),
                ),
            ],
          ),
        );
      },
    );
  }

  Widget _viewOnlyBadge(PdStrings s, bool pending) {
    return Material(
      color: const Color(0xF2161A21),
      elevation: 8,
      borderRadius: BorderRadius.circular(12),
      child: Padding(
        padding: const EdgeInsets.fromLTRB(10, 6, 6, 6),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Icon(
              Icons.visibility_off_outlined,
              size: 16,
              color: Color(0xFFFFB74D),
            ),
            const SizedBox(width: 6),
            Text(
              s.viewOnly,
              style: const TextStyle(fontSize: 12, fontWeight: FontWeight.w600),
            ),
            const SizedBox(width: 8),
            if (pending)
              Padding(
                padding: const EdgeInsets.symmetric(horizontal: 6),
                child: Text(
                  s.controlRequested,
                  style: const TextStyle(fontSize: 12, color: Colors.white70),
                ),
              )
            else
              TextButton(
                style: TextButton.styleFrom(
                  visualDensity: VisualDensity.compact,
                  padding: const EdgeInsets.symmetric(horizontal: 8),
                  minimumSize: Size.zero,
                  tapTargetSize: MaterialTapTargetSize.shrinkWrap,
                ),
                onPressed: _requestControl,
                child: Text(
                  s.requestControl,
                  style: const TextStyle(fontSize: 12),
                ),
              ),
          ],
        ),
      ),
    );
  }

  Widget _controlPrompt(PdStrings s, int requestId, String requester) {
    return Material(
      color: const Color(0xF2161A21),
      elevation: 18,
      borderRadius: BorderRadius.circular(14),
      child: Container(
        constraints: const BoxConstraints(maxWidth: 360),
        padding: const EdgeInsets.fromLTRB(14, 12, 10, 10),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(14),
          border: Border.all(color: Colors.white12),
        ),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                const Icon(
                  Icons.pan_tool_alt_outlined,
                  size: 18,
                  color: Color(0xFFFFB74D),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    s.controlWants(requester),
                    style: const TextStyle(
                      fontSize: 13,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ),
              ],
            ),
            const SizedBox(height: 8),
            Row(
              mainAxisAlignment: MainAxisAlignment.end,
              children: [
                TextButton(
                  onPressed: () => _respondControl(requestId, false),
                  child: Text(s.decline),
                ),
                const SizedBox(width: 6),
                FilledButton(
                  onPressed: () => _respondControl(requestId, true),
                  child: Text(s.accept),
                ),
              ],
            ),
          ],
        ),
      ),
    );
  }

  Widget _controlMessageCard(String message) {
    return Material(
      color: const Color(0xF2161A21),
      elevation: 10,
      borderRadius: BorderRadius.circular(12),
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 420),
        child: Padding(
          padding: const EdgeInsets.fromLTRB(12, 6, 4, 6),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              const Icon(
                Icons.info_outline,
                size: 16,
                color: Color(0xFF8AB4F8),
              ),
              const SizedBox(width: 8),
              Flexible(
                child: Text(message, style: const TextStyle(fontSize: 12)),
              ),
              IconButton(
                visualDensity: VisualDensity.compact,
                icon: const Icon(Icons.close, size: 16),
                onPressed: _clearControlMessage,
              ),
            ],
          ),
        ),
      ),
    );
  }

  /// The desktop Control center: the same features as the mobile panel, laid
  /// out as a popup menu.
  Widget _controlCenter(BuildContext context) {
    final s = PdStrings.of(context);
    final stats = _session?.stats.value ?? const <String, dynamic>{};
    final displays = _displaysOf(stats);
    final activeDisplay = (stats['display_index'] as num?)?.toInt() ?? 0;
    final maxHeight = MediaQuery.sizeOf(context).height - 80;

    return Material(
      color: const Color(0xF2161A21),
      elevation: 18,
      borderRadius: BorderRadius.circular(14),
      child: Container(
        width: 380,
        constraints: BoxConstraints(maxHeight: maxHeight.clamp(240, 900)),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(14),
          border: Border.all(color: Colors.white12),
        ),
        child: SingleChildScrollView(
          padding: const EdgeInsets.fromLTRB(14, 10, 14, 14),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  Text(
                    s.controlCenter,
                    style: const TextStyle(
                      fontSize: 15,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                  const Spacer(),
                  IconButton(
                    visualDensity: VisualDensity.compact,
                    icon: const Icon(Icons.close, size: 18),
                    onPressed: () => setState(() => _controlCenterOpen = false),
                  ),
                ],
              ),

              _ccSection(s.quality),
              _ccRow(
                s.imageQuality,
                trailing: _ccStepper(
                  label: _preset.label,
                  onMinus: () {
                    final i = QualityPreset.values.indexOf(_preset);
                    setState(() {
                      _customBitrateKbps = null;
                      _preset =
                          QualityPreset.values[(i - 1).clamp(
                            0,
                            QualityPreset.values.length - 1,
                          )];
                    });
                    _applyQuality();
                  },
                  onPlus: () {
                    final i = QualityPreset.values.indexOf(_preset);
                    setState(() {
                      _customBitrateKbps = null;
                      _preset =
                          QualityPreset.values[(i + 1).clamp(
                            0,
                            QualityPreset.values.length - 1,
                          )];
                    });
                    _applyQuality();
                  },
                ),
              ),
              _ccRow(
                s.frameRate,
                trailing: _ccStepper(
                  label: s.fps(_fps),
                  onMinus: () {
                    final i = kFrameRates.indexOf(_fps);
                    _fpsChosen = true;
                    setState(() {
                      _fps =
                          kFrameRates[(i - 1).clamp(0, kFrameRates.length - 1)];
                    });
                    _applyQuality();
                  },
                  onPlus: () {
                    final i = kFrameRates.indexOf(_fps);
                    _fpsChosen = true;
                    setState(() {
                      _fps =
                          kFrameRates[(i + 1).clamp(0, kFrameRates.length - 1)];
                    });
                    _applyQuality();
                  },
                ),
              ),
              _ccRow(
                s.codec,
                trailing: TextButton(
                  onPressed: () {
                    final i = kVideoCodecs.indexOf(_codec);
                    setState(() {
                      _codec = kVideoCodecs[(i + 1) % kVideoCodecs.length];
                    });
                    _applyQuality();
                  },
                  child: Text(videoCodecLabel(_codec)),
                ),
              ),
              _ccAction(
                icon: Icons.monitor_heart_outlined,
                label: s.displaySettings,
                onTap: () {
                  setState(() => _controlCenterOpen = false);
                  _openDisplaySettings(context);
                },
              ),

              _ccSection(s.screen),
              if (displays.isEmpty)
                _ccHint(s.noMonitor)
              else
                Wrap(
                  spacing: 6,
                  runSpacing: 6,
                  children: [
                    for (final d in displays)
                      _monitorTab(
                        label: s.monitorTab(
                          _monitorNumber(
                                stats,
                                (d['index'] as num?)?.toInt() ?? 0,
                              ) -
                              1,
                        ),
                        active:
                            ((d['index'] as num?)?.toInt() ?? 0) ==
                            activeDisplay,
                        onTap: () => _session?.selectDisplay(
                          (d['index'] as num?)?.toInt() ?? 0,
                        ),
                      ),
                    if (stats['virtual_supported'] == true)
                      _monitorTab(
                        label: _virtualDisplayEnabled
                            ? s.virtualMonitorOn
                            : s.addMonitor,
                        active: _virtualDisplayEnabled,
                        icon: _virtualDisplayEnabled ? Icons.check : Icons.add,
                        onTap: () {
                          setState(() {
                            _virtualDisplayEnabled = !_virtualDisplayEnabled;
                          });
                          _applyVirtualDisplay();
                        },
                      ),
                  ],
                ),

              _ccSection(s.window),
              Wrap(
                spacing: 6,
                runSpacing: 6,
                children: [
                  _ccSquare(
                    icon: _desktopFullscreen
                        ? Icons.fullscreen_exit
                        : Icons.fullscreen,
                    label: _desktopFullscreen ? s.exitFullscreen : s.fullscreen,
                    onTap: () => setState(
                      () => _desktopFullscreen = !_desktopFullscreen,
                    ),
                  ),
                  _ccSquare(
                    icon: Icons.desktop_windows_outlined,
                    label: s.showDesktop,
                    onTap: () => _session?.system(SystemAction.showDesktop),
                  ),
                  _ccSquare(
                    icon: Icons.grid_view,
                    label: s.taskView,
                    onTap: _taskView,
                  ),
                  _ccSquare(
                    icon: Icons.keyboard,
                    label: s.ctrlAltDel,
                    onTap: _ctrlAltDel,
                  ),
                ],
              ),

              _ccSection(s.privacy),
              _ccSwitch(
                label: s.privacyScreen,
                subtitle: s.privacyScreenBody,
                value: _privacyScreen,
                onChanged: _togglePrivacyScreen,
              ),
              _ccSwitch(
                label: 'Block local input',
                subtitle: _privacyScreen
                    ? 'Local keyboard and mouse stop working at the PC'
                    : 'Turn on Privacy screen first',
                value: _blockLocalInput,
                onChanged: _privacyScreen ? _toggleBlockLocalInput : null,
              ),

              _ccSection(s.sound),
              _ccSwitch(
                label: s.audio,
                subtitle: s.soundBody,
                value: _soundOn,
                onChanged: (_) => _toggleSound(),
              ),

              _ccSection('Recording'),
              _ccSwitch(
                label: 'Record session',
                subtitle: _recording
                    ? 'Saving to Videos\\PlanetDesk on this PC'
                    : 'Save this session as an MP4 on this PC',
                value: _recording,
                onChanged: _recordingBusy ? null : _toggleRecording,
              ),

              _ccSection(s.tools),
              _ccAction(
                icon: Icons.folder_open,
                label: s.filesFromPc,
                onTap: () {
                  setState(() => _controlCenterOpen = false);
                  _openFiles(context, FilesMode.fromPc);
                },
              ),
              _ccAction(
                icon: Icons.upload_file,
                label: s.filesToPc,
                onTap: () {
                  setState(() => _controlCenterOpen = false);
                  _openFiles(context, FilesMode.toPc);
                },
              ),
              _ccAction(
                icon: Icons.terminal,
                label: s.terminal,
                onTap: () {
                  setState(() => _controlCenterOpen = false);
                  _openTerminal(context);
                },
              ),
              _ccAction(
                icon: Icons.content_paste,
                label: s.clipboard,
                onTap: () {
                  setState(() => _controlCenterOpen = false);
                  _openClipboard(context);
                },
              ),
              _ccAction(
                icon: Icons.keyboard_command_key,
                label: s.shortcuts,
                onTap: () {
                  setState(() => _controlCenterOpen = false);
                  _openShortcuts(context);
                },
              ),
              _ccAction(
                icon: Icons.timer_outlined,
                label: s.powerTimer,
                onTap: () {
                  setState(() => _controlCenterOpen = false);
                  _openPowerTimer(context);
                },
              ),

              const SizedBox(height: 8),
              _ccSwitch(
                label: s.statsOverlay,
                value: _showStatsOverlay,
                onChanged: (v) => setState(() => _showStatsOverlay = v),
              ),
              const SizedBox(height: 8),
              OutlinedButton.icon(
                onPressed: () => Navigator.of(context).pop(),
                icon: const Icon(Icons.logout, size: 16),
                label: Text(s.endSession),
                style: OutlinedButton.styleFrom(
                  foregroundColor: const Color(0xFFFF8A80),
                  side: const BorderSide(color: Color(0x33FF8A80)),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _ccSection(String label) => Padding(
    padding: const EdgeInsets.only(top: 14, bottom: 4),
    child: Text(
      label.toUpperCase(),
      style: const TextStyle(
        fontSize: 10,
        letterSpacing: 1.1,
        color: Colors.white38,
        fontWeight: FontWeight.w700,
      ),
    ),
  );

  Widget _ccRow(String label, {required Widget trailing}) => Padding(
    padding: const EdgeInsets.symmetric(vertical: 2),
    child: Row(
      children: [
        Expanded(child: Text(label, style: const TextStyle(fontSize: 13))),
        trailing,
      ],
    ),
  );

  Widget _ccStepper({
    required String label,
    required VoidCallback onMinus,
    required VoidCallback onPlus,
  }) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        IconButton(
          visualDensity: VisualDensity.compact,
          icon: const Icon(Icons.remove, size: 16),
          onPressed: onMinus,
        ),
        SizedBox(
          width: 86,
          child: Text(
            label,
            textAlign: TextAlign.center,
            style: const TextStyle(fontSize: 12),
          ),
        ),
        IconButton(
          visualDensity: VisualDensity.compact,
          icon: const Icon(Icons.add, size: 16),
          onPressed: onPlus,
        ),
      ],
    );
  }

  Widget _ccAction({
    required IconData icon,
    required String label,
    required VoidCallback onTap,
  }) {
    return InkWell(
      borderRadius: BorderRadius.circular(8),
      onTap: onTap,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 8),
        child: Row(
          children: [
            Icon(icon, size: 17, color: Colors.white70),
            const SizedBox(width: 10),
            Text(label, style: const TextStyle(fontSize: 13)),
          ],
        ),
      ),
    );
  }

  Widget _ccHint(String text) => Padding(
    padding: const EdgeInsets.symmetric(vertical: 4),
    child: Text(
      text,
      style: const TextStyle(fontSize: 12, color: Colors.white38),
    ),
  );

  Widget _ccSwitch({
    required String label,
    String? subtitle,
    required bool value,
    required ValueChanged<bool>? onChanged,
  }) {
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 2),
      child: Row(
        children: [
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(label, style: const TextStyle(fontSize: 13)),
                if (subtitle != null)
                  Text(
                    subtitle,
                    style: const TextStyle(fontSize: 11, color: Colors.white38),
                  ),
              ],
            ),
          ),
          Switch(value: value, onChanged: onChanged),
        ],
      ),
    );
  }

  Widget _ccSquare({
    required IconData icon,
    required String label,
    required VoidCallback onTap,
  }) {
    return Material(
      color: Colors.white10,
      borderRadius: BorderRadius.circular(8),
      child: InkWell(
        borderRadius: BorderRadius.circular(8),
        onTap: onTap,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(icon, size: 15, color: Colors.white70),
              const SizedBox(width: 6),
              Text(label, style: const TextStyle(fontSize: 12)),
            ],
          ),
        ),
      ),
    );
  }

  /// Win+Tab: the "Développer toutes les fenêtres" button.
  void _taskView() {
    final s = _session;
    if (s == null) return;
    const win = 0x5B;
    const tab = 0x0F;
    s.key(win, down: true);
    s.key(tab, down: true);
    s.key(tab, down: false);
    s.key(win, down: false);
  }

  Future<void> _openShortcuts(BuildContext context) async {
    final action = await showModalBottomSheet<SystemAction>(
      context: context,
      backgroundColor: PlanetTheme.surfaceHigh,
      builder: (context) => StatefulBuilder(
        builder: (context, setSheetState) => SafeArea(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              const Padding(
                padding: EdgeInsets.symmetric(vertical: 12),
                child: Text(
                  'Windows shortcuts',
                  style: TextStyle(fontWeight: FontWeight.w600),
                ),
              ),
              SwitchListTile(
                secondary: const Icon(
                  Icons.visibility_off_outlined,
                  color: Colors.white70,
                ),
                title: const Text('Privacy screen'),
                subtitle: const Text(
                  'Blanks the PC screen, the stream keeps running',
                ),
                value: _privacyScreen,
                onChanged: (value) {
                  _togglePrivacyScreen(value);
                  setSheetState(() {});
                },
              ),
              SwitchListTile(
                secondary: const Icon(Icons.block, color: Colors.white70),
                title: const Text('Block local input'),
                subtitle: Text(
                  _privacyScreen
                      ? 'Blocks the keyboard and mouse at the PC'
                      : 'Turn on Privacy screen first',
                ),
                value: _blockLocalInput,
                onChanged: _privacyScreen
                    ? (value) {
                        _toggleBlockLocalInput(value);
                        setSheetState(() {});
                      }
                    : null,
              ),
              const Divider(height: 1, color: Colors.white12),
              _SheetRow(
                icon: Icons.lock_outline,
                label: 'Lock desktop',
                action: SystemAction.lock,
              ),
              _SheetRow(
                icon: Icons.restart_alt,
                label: 'Restart PC',
                action: SystemAction.reboot,
                destructive: true,
              ),
              _SheetRow(
                icon: Icons.power_settings_new,
                label: 'Shut down',
                action: SystemAction.shutdown,
                destructive: true,
              ),
              _SheetRow(
                icon: Icons.task_alt,
                label: 'Task manager',
                action: SystemAction.taskManager,
              ),
              _SheetRow(
                icon: Icons.keyboard,
                label: 'Show desktop',
                action: SystemAction.showDesktop,
              ),
              const SizedBox(height: 8),
            ],
          ),
        ),
      ),
    );
    if (action == null || !context.mounted) return;
    final destructive =
        action == SystemAction.reboot || action == SystemAction.shutdown;
    if (destructive) {
      final ok = await showDialog<bool>(
        context: context,
        builder: (context) => AlertDialog(
          title: Text(
            action == SystemAction.reboot
                ? 'Restart the PC?'
                : 'Shut down the PC?',
          ),
          content: const Text(
            'Everyone using that computer will be disconnected.',
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(context, false),
              child: const Text('Cancel'),
            ),
            FilledButton(
              onPressed: () => Navigator.pop(context, true),
              child: const Text('Confirm'),
            ),
          ],
        ),
      );
      if (ok != true) return;
    }
    _session?.system(action);
  }

  /// Text under "Schedule power": "Off" or "Shut down in 24 min".
  String _scheduleLabel(Map<String, dynamic> stats) {
    if (stats['schedule_active'] != true) return 'Off';
    final deadline = (stats['schedule_deadline_unix_s'] as num?)?.toInt() ?? 0;
    final action = _scheduleActionName(
      (stats['schedule_action'] as num?)?.toInt() ?? 0,
    );
    if (deadline <= 0) return '$action soon';
    final left = DateTime.fromMillisecondsSinceEpoch(
      deadline * 1000,
    ).difference(DateTime.now());
    if (left.isNegative) return '$action now';
    final minutes = left.inMinutes < 1 ? 1 : left.inMinutes;
    return '$action in $minutes min';
  }

  String _scheduleActionName(int code) => switch (code) {
    1 => 'Restart',
    2 => 'Sleep',
    _ => 'Shut down',
  };

  /// Arming happens on the host, so the timer keeps running after this session
  /// is closed. The sheet only chooses an action and a delay.
  Future<void> _openPowerTimer(BuildContext context) async {
    final active = _session?.stats.value['schedule_active'] == true;
    final action = await showModalBottomSheet<int>(
      context: context,
      backgroundColor: PlanetTheme.surfaceHigh,
      builder: (context) => SafeArea(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Padding(
              padding: EdgeInsets.symmetric(vertical: 12),
              child: Text(
                'Schedule power',
                style: TextStyle(fontWeight: FontWeight.w600),
              ),
            ),
            if (active)
              ListTile(
                leading: const Icon(Icons.timer_off_outlined),
                title: const Text('Cancel the timer'),
                onTap: () => Navigator.pop(context, -1),
              ),
            ListTile(
              leading: const Icon(Icons.power_settings_new),
              title: const Text('Shut down'),
              onTap: () => Navigator.pop(context, 0),
            ),
            ListTile(
              leading: const Icon(Icons.restart_alt),
              title: const Text('Restart'),
              onTap: () => Navigator.pop(context, 1),
            ),
            ListTile(
              leading: const Icon(Icons.bedtime_outlined),
              title: const Text('Sleep'),
              onTap: () => Navigator.pop(context, 2),
            ),
            const SizedBox(height: 8),
          ],
        ),
      ),
    );
    if (action == null || !context.mounted) return;
    if (action < 0) {
      _session?.shutdownSchedule(minutes: 0, action: 0);
      ScaffoldMessenger.of(
        context,
      ).showSnackBar(const SnackBar(content: Text('Power timer cancelled')));
      return;
    }
    final minutes = await showModalBottomSheet<int>(
      context: context,
      backgroundColor: PlanetTheme.surfaceHigh,
      builder: (context) => SafeArea(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Padding(
              padding: const EdgeInsets.symmetric(vertical: 12),
              child: Text(
                '${_scheduleActionName(action)} in…',
                style: const TextStyle(fontWeight: FontWeight.w600),
              ),
            ),
            for (final m in const [15, 30, 60, 120])
              ListTile(
                leading: const Icon(Icons.timer_outlined),
                title: Text('$m minutes'),
                onTap: () => Navigator.pop(context, m),
              ),
            const SizedBox(height: 8),
          ],
        ),
      ),
    );
    if (minutes == null || !context.mounted) return;
    _session?.shutdownSchedule(minutes: minutes, action: action);
    ScaffoldMessenger.of(context).showSnackBar(
      SnackBar(
        content: Text(
          '${_scheduleActionName(action)} requested in $minutes minutes. '
          'The host keeps the timer if you disconnect.',
        ),
      ),
    );
  }
}

/// Live host/stream counters for the desktop overlay. Every value is optional:
/// an older host may omit a key, and the row is simply not drawn.
class _DesktopStatsOverlay extends StatelessWidget {
  const _DesktopStatsOverlay({required this.stats, required this.strings});

  final ValueListenable<Map<String, dynamic>> stats;
  final PdStrings strings;

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<Map<String, dynamic>>(
      valueListenable: stats,
      builder: (context, data, _) {
        int? number(List<String> keys) {
          for (final key in keys) {
            final value = data[key];
            if (value is num) return value.round();
          }
          return null;
        }

        final fps = number(['fps']);
        final kbps = number(['kbps', 'bitrate_kbps']);
        final rtt = number(['rtt_ms', 'rtt']);
        final loss = number(['loss_pct', 'loss']);
        final codec = (data['codec'] as String?)?.replaceAll('_', ' ');
        final transport = data['transport'];
        final transportLabel = transport == 'relay' || transport == 'cloud'
            ? strings.remoteRelay
            : null;

        final rows = <Widget>[
          if (fps != null) _row(strings.fps(fps), fps.toString()),
          if (kbps != null) _row(strings.kbps(kbps), kbps.toString()),
          if (rtt != null) _row(strings.latency, strings.ms(rtt)),
          if (loss != null) _row(strings.dropped, '$loss %'),
          if (transportLabel != null) _row(strings.transport, transportLabel),
          if (codec != null && codec.isNotEmpty)
            _row(strings.codec, codec.toUpperCase()),
        ];

        return Container(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
          decoration: BoxDecoration(
            color: const Color(0xE60B0D12),
            borderRadius: BorderRadius.circular(10),
            border: Border.all(color: Colors.white12),
          ),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: rows,
          ),
        );
      },
    );
  }

  Widget _row(String label, String value) => Padding(
    padding: const EdgeInsets.symmetric(vertical: 2),
    child: Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        SizedBox(
          width: 96,
          child: Text(
            label,
            style: const TextStyle(fontSize: 11, color: Colors.white54),
          ),
        ),
        Text(
          value,
          style: const TextStyle(fontSize: 12, fontWeight: FontWeight.w600),
        ),
      ],
    ),
  );
}

class _VideoSurface extends StatelessWidget {
  const _VideoSurface({
    required this.session,
    required this.error,
    required this.onPassword,
    required this.timedOut,
    required this.onRetry,
    required this.view,
    required this.onDown,
    required this.onMove,
    required this.onHover,
    required this.onUp,
    required this.onScroll,
    required this.annotating,
    required this.strokes,
    required this.strokeRev,
    required this.failure,
  });

  final NativeSession? session;
  final String? error;
  final Future<void> Function(String) onPassword;
  final bool timedOut;
  final VoidCallback onRetry;
  final RemoteViewTransform view;
  final void Function(PointerDownEvent, Size, Size) onDown;
  final void Function(PointerMoveEvent, Size, Size) onMove;
  final void Function(PointerHoverEvent, Size, Size) onHover;
  final void Function(PointerUpEvent, Size, Size) onUp;
  final void Function(PointerScrollEvent) onScroll;
  final bool annotating;
  final List<List<Offset>> strokes;
  final ValueListenable<int> strokeRev;
  final ValueListenable<(String, bool)> failure;

  @override
  Widget build(BuildContext context) {
    if (error != null) {
      return _Placeholder(
        title: 'Controller core unavailable',
        detail: error!,
        spinner: false,
      );
    }
    final s = session;
    if (s == null) {
      return const _Placeholder(title: 'Starting session', detail: '');
    }
    return AnimatedBuilder(
      animation: Listenable.merge([s.image, s.videoSize, failure]),
      builder: (context, _) {
        final (streamError, signInRequired) = failure.value;
        if (streamError.isNotEmpty) {
          // The host asks for its connection password after the account token.
          // Keep the user on the picture instead of a dead "Connection failed".
          if (streamError.contains('password required')) {
            return _PasswordPanel(onSubmit: onPassword);
          }
          return _Placeholder(
            title: signInRequired
                ? 'Sign in required'
                : streamError == 'session expired'
                ? 'Reconnecting'
                : streamError.contains('account')
                ? 'This PC belongs to another account'
                : 'Connection failed',
            detail: streamError,
            spinner: false,
          );
        }
        final image = s.image.value;
        final texture = s.textureId;
        final surfaceView = s.surfaceViewActive;
        final hwSize = s.videoSize.value;
        final Size imageSize;
        final Widget picture;
        if (surfaceView && hwSize != null) {
          // SurfaceView path: the decoder paints into a native layer behind
          // Flutter, so this area is left transparent (see _SurfaceVideo).
          imageSize = hwSize;
          picture = const ColoredBox(color: Colors.transparent);
        } else if (texture != null && hwSize != null) {
          // Hardware fallback: MediaCodec renders into this texture directly.
          imageSize = hwSize;
          picture = Texture(
            textureId: texture,
            filterQuality: FilterQuality.low,
          );
        } else if (image != null) {
          imageSize = Size(image.width.toDouble(), image.height.toDouble());
          picture = RawImage(image: image, fit: BoxFit.fill);
        } else if (timedOut) {
          return _Placeholder(
            title: s.stats.value['connected'] == true
                ? 'Connected, but no picture'
                : 'Could not reach the PC',
            detail: s.stats.value['connected'] == true
                ? 'The PC answered but sent no video. Update PlanetDesk on '
                      'the PC, then try again.'
                : 'Check that the PC is on, PlanetDesk is running and '
                      'both devices are online.',
            spinner: false,
            onRetry: onRetry,
          );
        } else {
          return const _Placeholder(
            title: 'Waiting for video stream',
            detail: 'Make sure PlanetDesk is running on the PC',
          );
        }
        return LayoutBuilder(
          builder: (context, constraints) {
            final box = constraints.biggest;
            final viewTransform = Matrix4.identity()
              ..translateByDouble(
                view.pan.dx + view.nudge.dx,
                view.pan.dy + view.nudge.dy,
                0,
                1,
              )
              ..scaleByDouble(view.scale, view.scale, view.scale, 1);
            final stack = Stack(
              children: [
                Positioned.fill(
                  child: ClipRect(
                    child: Transform(
                      alignment: Alignment.center,
                      transform: viewTransform,
                      child: FittedBox(
                        fit: BoxFit.contain,
                        child: SizedBox(
                          width: imageSize.width,
                          height: imageSize.height,
                          child: picture,
                        ),
                      ),
                    ),
                  ),
                ),
                // Local echo of the strokes, so the drawing appears without
                // waiting for the host round trip.
                if (annotating)
                  Positioned.fill(
                    child: IgnorePointer(
                      child: RepaintBoundary(
                        child: AnimatedBuilder(
                          animation: strokeRev,
                          builder: (context, _) => CustomPaint(
                            painter: _StrokePainter(
                              strokes: strokes,
                              imageSize: imageSize,
                              view: view,
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
              ],
            );
            return Listener(
              onPointerDown: (e) => onDown(e, box, imageSize),
              onPointerMove: (e) => onMove(e, box, imageSize),
              onPointerHover: (e) => onHover(e, box, imageSize),
              onPointerUp: (e) => onUp(e, box, imageSize),
              onPointerCancel: (e) => onUp(
                PointerUpEvent(position: e.position, kind: e.kind),
                box,
                imageSize,
              ),
              onPointerSignal: (e) {
                if (e is PointerScrollEvent) onScroll(e);
              },
              child: surfaceView
                  ? _SurfaceVideo(
                      session: s,
                      imageSize: imageSize,
                      view: view,
                      child: stack,
                    )
                  : stack,
            );
          },
        );
      },
    );
  }
}

/// Reports the letterboxed picture rect to the native layer so the SurfaceView
/// lands exactly where Flutter would have drawn the texture.
class _SurfaceVideo extends StatefulWidget {
  const _SurfaceVideo({
    required this.session,
    required this.imageSize,
    required this.view,
    required this.child,
  });

  final NativeSession session;
  final Size imageSize;
  final RemoteViewTransform view;
  final Widget child;

  @override
  State<_SurfaceVideo> createState() => _SurfaceVideoState();
}

class _SurfaceVideoState extends State<_SurfaceVideo> {
  Rect? _reported;

  @override
  Widget build(BuildContext context) {
    WidgetsBinding.instance.addPostFrameCallback((_) => _report());
    return widget.child;
  }

  void _report() {
    if (!mounted) return;
    final box = context.findRenderObject() as RenderBox?;
    if (box == null || !box.hasSize) return;
    final size = box.size;
    final image = widget.imageSize;
    if (size.isEmpty || image.width <= 0 || image.height <= 0) return;
    // Same fit as the FittedBox above, plus the current zoom and pan, so the
    // native layer stays glued to the Flutter picture.
    final shown = widget.view.viewRect(size, image);
    final origin = box.localToGlobal(shown.topLeft);
    final dpr = MediaQuery.devicePixelRatioOf(context);
    final rect = Rect.fromLTWH(
      (origin.dx * dpr).roundToDouble(),
      (origin.dy * dpr).roundToDouble(),
      (shown.width * dpr).roundToDouble(),
      (shown.height * dpr).roundToDouble(),
    );
    if (rect == _reported) return;
    _reported = rect;
    widget.session.setVideoRect(rect);
  }

  @override
  void dispose() {
    widget.session.hideVideo();
    super.dispose();
  }
}

class _Rail extends StatelessWidget {
  const _Rail({
    required this.axis,
    required this.panelOpen,
    required this.annotating,
    required this.onAnnotate,
    required this.onPanel,
    required this.onKeyboard,
    required this.onMouse,
    required this.onVirtualControls,
    required this.virtualControls,
    this.mouseActive = false,
    this.keyboardActive = false,
    required this.touchTools,
    required this.onShowDesktop,
    required this.onTaskView,
  });

  final Axis axis;
  final bool panelOpen;
  final bool annotating;
  final VoidCallback onAnnotate;
  final VoidCallback onPanel;
  final VoidCallback onKeyboard;
  final VoidCallback onMouse;
  final VoidCallback onVirtualControls;
  final bool virtualControls;
  final bool mouseActive;
  final bool keyboardActive;

  /// False on a desktop controller, where the pointer and keys are real.
  final bool touchTools;
  final VoidCallback onShowDesktop;
  final VoidCallback onTaskView;

  @override
  Widget build(BuildContext context) {
    final buttons = [
      _RailButton(
        icon: Icons.view_sidebar_outlined,
        label: 'Panel',
        active: panelOpen,
        onTap: onPanel,
      ),
      if (touchTools)
        _RailButton(
          icon: Icons.mouse_outlined,
          label: 'Mouse',
          active: mouseActive,
          onTap: onMouse,
        ),
      _RailButton(
        icon: Icons.keyboard_alt_outlined,
        label: 'Keyboard',
        active: keyboardActive,
        onTap: onKeyboard,
      ),
      if (touchTools)
        _RailButton(
          icon: Icons.sports_esports_outlined,
          label: 'Controls',
          active: virtualControls,
          onTap: onVirtualControls,
        ),
      _RailButton(
        icon: Icons.edit_outlined,
        label: 'Annotate',
        active: annotating,
        onTap: onAnnotate,
      ),
      _RailButton(
        icon: Icons.desktop_windows_outlined,
        label: 'Desktop',
        onTap: onShowDesktop,
      ),
      _RailButton(
        icon: Icons.grid_view_outlined,
        label: 'Windows',
        onTap: onTaskView,
      ),
    ];
    return axis == Axis.vertical
        // Seven 76 dp buttons can overflow a short landscape screen, so the
        // column scrolls instead of throwing a layout error.
        ? Center(
            child: SingleChildScrollView(
              child: Column(mainAxisSize: MainAxisSize.min, children: buttons),
            ),
          )
        // Seven buttons do not fit a ~390 dp portrait phone: share the row.
        : Row(children: [for (final b in buttons) Expanded(child: b)]);
  }
}

class _RailButton extends StatelessWidget {
  const _RailButton({
    required this.icon,
    required this.label,
    required this.onTap,
    this.active = false,
  });

  final IconData icon;
  final String label;
  final VoidCallback onTap;
  final bool active;

  @override
  Widget build(BuildContext context) {
    final color = active ? PlanetTheme.accent : Colors.white70;
    return Padding(
      padding: const EdgeInsets.all(4),
      child: InkWell(
        borderRadius: BorderRadius.circular(14),
        onTap: onTap,
        child: Container(
          width: 76,
          padding: const EdgeInsets.symmetric(vertical: 8),
          decoration: BoxDecoration(
            color: Colors.black.withValues(alpha: 0.35),
            borderRadius: BorderRadius.circular(14),
          ),
          child: Column(
            children: [
              Icon(icon, color: color, size: 22),
              const SizedBox(height: 4),
              Text(
                label,
                textAlign: TextAlign.center,
                style: TextStyle(fontSize: 10, color: color),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// Resolution and role of one entry from the host's `displays` list, e.g.
/// "1920×1080 · main monitor". Windows device names stay on the host: they
/// mean nothing to the person holding the tablet.
String _displaySubtitle(Map<String, dynamic> display) {
  final w = (display['width'] as num?)?.toInt() ?? 0;
  final h = (display['height'] as num?)?.toInt() ?? 0;
  final virtual = display['virtual'] == true;
  final primary = display['primary'] == true;
  final role = virtual
      ? 'virtual, this tablet'
      : (primary ? 'main monitor' : 'secondary monitor');
  return w > 0 && h > 0 ? '$w×$h · $role' : role;
}

/// Host displays with the main monitor first, so "Monitor 1" is always the
/// main screen (Windows enumeration order is not).
List<Map<String, dynamic>> _orderedDisplays(Map<String, dynamic> stats) {
  final list = [...?(stats['displays'] as List?)?.cast<Map<String, dynamic>>()];
  int rank(Map<String, dynamic> d) =>
      d['virtual'] == true ? 2 : (d['primary'] == true ? 0 : 1);
  list.sort((a, b) {
    final r = rank(a).compareTo(rank(b));
    return r != 0
        ? r
        : (a['index'] as num).toInt().compareTo((b['index'] as num).toInt());
  });
  return list;
}

/// "Monitor 1" style number for the host display at enumeration [index].
int _monitorNumber(Map<String, dynamic> stats, int index) {
  final at = _orderedDisplays(
    stats,
  ).indexWhere((d) => (d['index'] as num).toInt() == index);
  return at < 0 ? index + 1 : at + 1;
}

/// "Monitor 2" for the display the host is currently capturing.
String _monitorLabel(Map<String, dynamic> stats) {
  final index = (stats['display_index'] as num?)?.toInt() ?? 0;
  return 'Monitor ${_monitorNumber(stats, index)}';
}

class _Panel extends StatelessWidget {
  const _Panel({
    required this.quality,
    required this.inputMode,
    required this.onClose,
    required this.onQuit,
    required this.onScreen,
    required this.monitor,
    required this.soundOn,
    required this.onSound,
    required this.onInputMode,
    required this.mouseSensitivity,
    required this.onMouseSensitivity,
    required this.scrollLocked,
    required this.onScrollLocked,
    required this.privacyScreen,
    required this.onPrivacyScreen,
    required this.onShortcuts,
    required this.link,
    required this.powerTimer,
    required this.onPowerTimer,
    required this.onClipboard,
    required this.onTerminal,
    required this.onFilesFromPc,
    required this.onFilesToPc,
    required this.onDisplay,
    required this.fps,
    required this.codec,
  });

  /// Preset name, or the Mbps label when a custom bitrate is active.
  final String quality;
  final InputMode inputMode;
  final VoidCallback onClose;
  final VoidCallback onQuit;
  final VoidCallback onScreen;

  /// Which monitor is on screen right now, e.g. "Monitor 2".
  final String monitor;
  final bool soundOn;
  final VoidCallback onSound;
  final ValueChanged<InputMode> onInputMode;
  final double mouseSensitivity;
  final ValueChanged<double> onMouseSensitivity;
  final bool scrollLocked;
  final ValueChanged<bool> onScrollLocked;
  final bool privacyScreen;
  final ValueChanged<bool> onPrivacyScreen;
  final VoidCallback onShortcuts;
  final ValueListenable<Map<String, dynamic>> link;
  final String powerTimer;
  final VoidCallback onPowerTimer;
  final VoidCallback onClipboard;
  final VoidCallback onTerminal;
  final VoidCallback onFilesFromPc;
  final VoidCallback onFilesToPc;
  final VoidCallback onDisplay;
  final int fps;
  final String codec;

  @override
  Widget build(BuildContext context) {
    return Container(
      decoration: BoxDecoration(
        color: PlanetTheme.surfaceHigh.withValues(alpha: 0.97),
        borderRadius: const BorderRadius.only(
          topLeft: Radius.circular(18),
          bottomLeft: Radius.circular(18),
        ),
        border: Border.all(color: Colors.white12),
      ),
      child: SafeArea(
        child: ListView(
          padding: const EdgeInsets.all(14),
          children: [
            Row(
              children: [
                IconButton(
                  onPressed: onClose,
                  icon: const Icon(Icons.chevron_left),
                ),
                const Spacer(),
                const Text(
                  'Panel',
                  style: TextStyle(fontWeight: FontWeight.w600),
                ),
                const Spacer(),
                // The open panel covers the rail, so it shows the meter too.
                LinkMeter(stats: link),
              ],
            ),
            const SizedBox(height: 8),
            Row(
              children: [
                _ActionTile(
                  icon: Icons.monitor,
                  label: 'Switch monitor',
                  subtitle: monitor,
                  onTap: onScreen,
                ),
                _ActionTile(
                  icon: soundOn ? Icons.volume_up : Icons.volume_off,
                  label: 'Sound',
                  onTap: onSound,
                ),
                _ActionTile(icon: Icons.logout, label: 'Quit', onTap: onQuit),
              ],
            ),
            const SizedBox(height: 18),
            _Segmented(mode: inputMode, onChanged: onInputMode),
            const SizedBox(height: 12),
            _Card(
              child: Padding(
                padding: const EdgeInsets.fromLTRB(14, 8, 14, 4),
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Row(
                      children: [
                        Expanded(
                          child: Text(
                            inputMode == InputMode.touch
                                ? 'Scroll speed (touch mode)'
                                : inputMode == InputMode.cursor
                                ? 'Mouse sensitivity (cursor mode)'
                                : 'Mouse sensitivity (game mode)',
                          ),
                        ),
                        Text(
                          '${mouseSensitivity.toStringAsFixed(1)}×',
                          style: const TextStyle(
                            color: Colors.white70,
                            fontSize: 12,
                          ),
                        ),
                      ],
                    ),
                    Slider(
                      value: mouseSensitivity,
                      min: 0.5,
                      max: 4,
                      divisions: 14,
                      label: '${mouseSensitivity.toStringAsFixed(1)}×',
                      onChanged: onMouseSensitivity,
                    ),
                  ],
                ),
              ),
            ),
            const SizedBox(height: 12),
            _Card(
              child: SwitchListTile(
                title: const Text('Scroll lock'),
                subtitle: const Text(
                  'Blocks wheel and two-finger scrolling on the host',
                ),
                value: scrollLocked,
                onChanged: onScrollLocked,
              ),
            ),
            const SizedBox(height: 12),
            _Card(
              child: SwitchListTile(
                title: const Text('Privacy screen'),
                subtitle: const Text(
                  'Blanks the host monitor, the stream keeps running',
                ),
                value: privacyScreen,
                onChanged: onPrivacyScreen,
              ),
            ),
            const SizedBox(height: 18),
            _GroupRow(
              icon: Icons.monitor_outlined,
              label: 'Display',
              trailing: '$fps FPS · $quality · ${videoCodecLabel(codec)}',
              onTap: onDisplay,
            ),
            const SizedBox(height: 18),
            Text(
              'Tools',
              style: TextStyle(
                color: Colors.white.withValues(alpha: 0.6),
                fontSize: 12,
              ),
            ),
            const SizedBox(height: 8),
            Builder(
              builder: (context) => _GroupRow(
                icon: Icons.swap_vert,
                label: 'File transfers',
                trailing: 'PC ⇄ phone',
                onTap: () => showModalBottomSheet<void>(
                  context: context,
                  builder: (sheet) => SafeArea(
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        ListTile(
                          leading: const Icon(Icons.download_outlined),
                          title: const Text('Download from PC'),
                          onTap: () {
                            Navigator.pop(sheet);
                            onFilesFromPc();
                          },
                        ),
                        ListTile(
                          leading: const Icon(Icons.upload_outlined),
                          title: const Text('Upload to PC'),
                          onTap: () {
                            Navigator.pop(sheet);
                            onFilesToPc();
                          },
                        ),
                      ],
                    ),
                  ),
                ),
              ),
            ),
            _GroupRow(
              icon: Icons.content_paste,
              label: 'Clipboard',
              onTap: onClipboard,
            ),
            _GroupRow(
              icon: Icons.terminal,
              label: 'Terminal',
              onTap: onTerminal,
            ),
            _GroupRow(
              icon: Icons.keyboard,
              label: 'Windows shortcuts',
              onTap: onShortcuts,
            ),
            _GroupRow(
              icon: Icons.timer_outlined,
              label: 'Schedule power',
              trailing: powerTimer,
              onTap: onPowerTimer,
            ),
          ],
        ),
      ),
    );
  }
}

class _ActionTile extends StatelessWidget {
  const _ActionTile({
    required this.icon,
    required this.label,
    required this.onTap,
    this.subtitle,
  });

  final IconData icon;
  final String label;
  final VoidCallback onTap;

  /// Current state under the label, e.g. which monitor is on screen.
  final String? subtitle;

  @override
  Widget build(BuildContext context) {
    final subtitle = this.subtitle;
    return Expanded(
      child: InkWell(
        borderRadius: BorderRadius.circular(12),
        onTap: onTap,
        child: Column(
          children: [
            Icon(icon, size: 20, color: Colors.white70),
            const SizedBox(height: 6),
            Text(
              label,
              style: const TextStyle(fontSize: 10, color: Colors.white70),
            ),
            if (subtitle != null && subtitle.isNotEmpty) ...[
              const SizedBox(height: 2),
              Text(
                subtitle,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                textAlign: TextAlign.center,
                style: const TextStyle(fontSize: 9, color: Colors.white38),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

class _Segmented extends StatelessWidget {
  const _Segmented({required this.mode, required this.onChanged});

  final InputMode mode;
  final ValueChanged<InputMode> onChanged;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.all(3),
      decoration: BoxDecoration(
        color: Colors.white10,
        borderRadius: BorderRadius.circular(12),
      ),
      child: Row(
        children: [
          _segment('Touch mode', InputMode.touch),
          _segment('Cursor mode', InputMode.cursor),
          _segment('Game mode', InputMode.relative),
        ],
      ),
    );
  }

  Widget _segment(String label, InputMode value) {
    final selected = mode == value;
    return Expanded(
      child: GestureDetector(
        onTap: () => onChanged(value),
        child: Container(
          padding: const EdgeInsets.symmetric(vertical: 10),
          decoration: BoxDecoration(
            color: selected ? PlanetTheme.accent : Colors.transparent,
            borderRadius: BorderRadius.circular(10),
          ),
          child: Text(
            label,
            textAlign: TextAlign.center,
            style: TextStyle(
              fontSize: 12,
              color: selected ? Colors.white : Colors.white70,
            ),
          ),
        ),
      ),
    );
  }
}

class _Card extends StatelessWidget {
  const _Card({required this.child});

  final Widget child;

  @override
  Widget build(BuildContext context) {
    return Container(
      decoration: BoxDecoration(
        color: Colors.white10,
        borderRadius: BorderRadius.circular(14),
      ),
      child: child,
    );
  }
}

class _GroupRow extends StatelessWidget {
  const _GroupRow({
    required this.icon,
    required this.label,
    this.trailing,
    this.onTap,
  });

  final IconData icon;
  final String label;
  final String? trailing;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    return InkWell(
      onTap: onTap,
      child: Padding(
        padding: const EdgeInsets.symmetric(vertical: 12, horizontal: 6),
        child: Row(
          children: [
            Icon(icon, size: 20, color: Colors.white70),
            const SizedBox(width: 12),
            Expanded(child: Text(label)),
            if (trailing != null)
              Text(
                trailing!,
                style: const TextStyle(fontSize: 12, color: Colors.white54),
              ),
            const Icon(Icons.chevron_right, size: 18, color: Colors.white38),
          ],
        ),
      ),
    );
  }
}

class _SheetRow extends StatelessWidget {
  const _SheetRow({
    required this.icon,
    required this.label,
    required this.action,
    this.destructive = false,
  });

  final IconData icon;
  final String label;
  final SystemAction action;
  final bool destructive;

  @override
  Widget build(BuildContext context) {
    final color = destructive ? PlanetTheme.danger : Colors.white;
    return ListTile(
      leading: Icon(icon, color: color),
      title: Text(label, style: TextStyle(color: color)),
      onTap: () => Navigator.pop(context, action),
    );
  }
}

/// Password gate shown when the PC is configured with a connection password.
class _PasswordPanel extends StatefulWidget {
  const _PasswordPanel({required this.onSubmit});

  final Future<void> Function(String) onSubmit;

  @override
  State<_PasswordPanel> createState() => _PasswordPanelState();
}

class _PasswordPanelState extends State<_PasswordPanel> {
  final TextEditingController _controller = TextEditingController();
  bool _busy = false;

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  Future<void> _submit() async {
    if (_busy) return;
    setState(() => _busy = true);
    try {
      await widget.onSubmit(_controller.text);
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    return Container(
      decoration: const BoxDecoration(
        gradient: RadialGradient(
          colors: [Color(0xFF182236), Color(0xFF07090D)],
          radius: 1.2,
        ),
      ),
      alignment: Alignment.center,
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 320),
        child: Padding(
          padding: const EdgeInsets.all(24),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              const Icon(Icons.lock_outline, color: Colors.white70, size: 30),
              const SizedBox(height: 12),
              Text(
                'Connection password',
                textAlign: TextAlign.center,
                style: Theme.of(
                  context,
                ).textTheme.bodyMedium?.copyWith(color: Colors.white),
              ),
              const SizedBox(height: 6),
              Text(
                'This PC asks for the password set in its PlanetDesk window.',
                textAlign: TextAlign.center,
                style: Theme.of(
                  context,
                ).textTheme.bodySmall?.copyWith(color: Colors.white38),
              ),
              const SizedBox(height: 16),
              TextField(
                controller: _controller,
                autofocus: true,
                obscureText: true,
                enabled: !_busy,
                textInputAction: TextInputAction.go,
                onSubmitted: (_) => _submit(),
                style: const TextStyle(color: Colors.white),
                decoration: const InputDecoration(
                  hintText: 'Password',
                  prefixIcon: Icon(Icons.key_outlined),
                ),
              ),
              const SizedBox(height: 12),
              FilledButton(
                onPressed: _busy ? null : _submit,
                child: _busy
                    ? const SizedBox(
                        width: 16,
                        height: 16,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : const Text('Connect'),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _Placeholder extends StatelessWidget {
  const _Placeholder({
    required this.title,
    required this.detail,
    this.spinner = true,
    this.onRetry,
  });

  final String title;
  final String detail;
  final bool spinner;
  final VoidCallback? onRetry;

  @override
  Widget build(BuildContext context) {
    return Container(
      decoration: const BoxDecoration(
        gradient: RadialGradient(
          colors: [Color(0xFF182236), Color(0xFF07090D)],
          radius: 1.2,
        ),
      ),
      alignment: Alignment.center,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          if (spinner)
            const SizedBox(
              width: 28,
              height: 28,
              child: CircularProgressIndicator(strokeWidth: 2.5),
            ),
          if (spinner) const SizedBox(height: 16),
          Text(
            title,
            style: Theme.of(
              context,
            ).textTheme.bodyMedium?.copyWith(color: Colors.white70),
          ),
          if (detail.isNotEmpty) ...[
            const SizedBox(height: 4),
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 40),
              child: Text(
                detail,
                textAlign: TextAlign.center,
                style: Theme.of(
                  context,
                ).textTheme.bodySmall?.copyWith(color: Colors.white38),
              ),
            ),
          ],
          if (onRetry != null) ...[
            const SizedBox(height: 16),
            FilledButton.icon(
              onPressed: onRetry,
              icon: const Icon(Icons.refresh),
              label: const Text('Retry'),
            ),
          ],
        ],
      ),
    );
  }
}

/// Paints the local echo of the annotation strokes over the stream. Points are
/// normalized 0..1 of the host picture, so it uses the same letterbox fit as
/// the video to stay aligned.
class _StrokePainter extends CustomPainter {
  _StrokePainter({
    required this.strokes,
    required this.imageSize,
    required this.view,
  });

  final List<List<Offset>> strokes;
  final Size imageSize;
  final RemoteViewTransform view;

  @override
  void paint(Canvas canvas, Size size) {
    if (imageSize.isEmpty || size.isEmpty) return;
    final paint = Paint()
      ..color = const Color(0xFFE53935)
      ..strokeWidth = 4
      ..strokeCap = StrokeCap.round
      ..strokeJoin = StrokeJoin.round
      ..style = PaintingStyle.stroke;
    for (final stroke in strokes) {
      if (stroke.isEmpty) continue;
      if (stroke.length == 1) {
        final p = view.toLocal(stroke.first, size, imageSize);
        canvas.drawCircle(p, 2, Paint()..color = paint.color);
        continue;
      }
      final path = Path();
      final first = view.toLocal(stroke.first, size, imageSize);
      path.moveTo(first.dx, first.dy);
      for (final point in stroke.skip(1)) {
        final p = view.toLocal(point, size, imageSize);
        path.lineTo(p.dx, p.dy);
      }
      canvas.drawPath(path, paint);
    }
  }

  // The stroke lists are mutated in place, so every rebuild must repaint.
  @override
  bool shouldRepaint(_StrokePainter oldDelegate) => true;
}
