import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';

import 'models.dart';

/// Persisted list of hosts this controller can open.
///
/// Saved as JSON in the app's own data directory. Deliberately dependency-free:
/// a plugin would force Developer Mode symlinks on Windows and is overkill for
/// one small file.
class DeviceStore extends ChangeNotifier {
  DeviceStore._();

  static final DeviceStore instance = DeviceStore._();

  static const _fileName = 'devices.json';

  List<Device> _devices = const [];
  List<Device> get devices => List.unmodifiable(_devices);
  bool get isEmpty => _devices.isEmpty;

  /// Tests run without touching the filesystem (dart:io futures hang the
  /// widget-test zone at shutdown).
  @visibleForTesting
  bool memoryOnly = false;

  /// Directory that survives app restarts on each platform we ship.
  Directory _dir() {
    if (Platform.isAndroid || Platform.isIOS) {
      return Directory('/data/data/com.hopollo.planetdesk/files');
    }
    if (Platform.isWindows) {
      final appData = Platform.environment['APPDATA'];
      if (appData != null && appData.isNotEmpty) {
        return Directory('$appData\\PlanetDesk');
      }
    }
    final home = Platform.environment['HOME'] ?? '.';
    return Directory('$home/.planetdesk');
  }

  File get _file => File('${_dir().path}${Platform.pathSeparator}$_fileName');

  Future<void> load() async {
    if (memoryOnly) {
      notifyListeners();
      return;
    }
    try {
      final file = _file;
      if (!await file.exists()) {
        _devices = const [];
        notifyListeners();
        return;
      }
      final raw = await file.readAsString();
      final list = (jsonDecode(raw) as List).cast<Map<String, dynamic>>();
      _devices = list.map(Device.fromJson).toList(growable: false);
    } catch (_) {
      // A corrupted file must never block the app.
      _devices = const [];
    }
    notifyListeners();
  }

  Future<void> save() async {
    if (memoryOnly) return;
    try {
      final dir = _dir();
      if (!await dir.exists()) await dir.create(recursive: true);
      final json = jsonEncode(_devices.map((d) => d.toJson()).toList());
      await _file.writeAsString(json, flush: true);
    } catch (_) {
      // Storage is best effort; the session still works without it.
    }
  }

  /// Adds or replaces a host (matched by id, then by address).
  Future<void> upsert(Device device) async {
    final next = [..._devices];
    final byId = next.indexWhere((d) => d.id == device.id);
    final byAddress = next.indexWhere((d) => d.address == device.address);
    final index = byId >= 0 ? byId : byAddress;
    if (index >= 0) {
      next[index] = device;
    } else {
      next.add(device);
    }
    _devices = next;
    notifyListeners();
    await save();
  }

  Future<void> remove(String id) async {
    _devices = _devices.where((d) => d.id != id).toList(growable: false);
    notifyListeners();
    await save();
  }

  /// Seeds the list for tests and first-run demos.
  @visibleForTesting
  Future<void> replaceAll(List<Device> devices) async {
    _devices = List.unmodifiable(devices);
    notifyListeners();
    await save();
  }
}
