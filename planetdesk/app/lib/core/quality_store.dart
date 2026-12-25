import 'dart:convert';
import 'dart:io';

import 'models.dart';

/// Image quality the user last picked on their own network.
class LanQuality {
  const LanQuality(this.preset, this.customKbps);

  final QualityPreset preset;

  /// Null follows [preset].
  final int? customKbps;

  Map<String, dynamic> toJson() => {
    'preset': preset.name,
    if (customKbps != null) 'customKbps': customKbps,
  };

  /// Null when [json] is not something this version understands.
  static LanQuality? fromJson(Object? json) {
    if (json is! Map) return null;
    final preset = QualityPreset.values.asNameMap()[json['preset']];
    if (preset == null) return null;
    final custom = json['customKbps'];
    return LanQuality(
      preset,
      custom is num ? snapBitrateKbps(custom.toDouble()) : null,
    );
  }

  @override
  bool operator ==(Object other) =>
      other is LanQuality &&
      other.preset == preset &&
      other.customKbps == customKbps;

  @override
  int get hashCode => Object.hash(preset, customKbps);
}

/// Saved on the device in a small JSON file (plugin-free like the keybinds).
class QualityStore {
  static File get _file {
    String dir;
    if (Platform.isAndroid || Platform.isIOS) {
      dir = '/data/data/com.hopollo.planetdesk/files';
    } else if (Platform.isWindows &&
        (Platform.environment['APPDATA'] ?? '').isNotEmpty) {
      dir = '${Platform.environment['APPDATA']}\\PlanetDesk';
    } else {
      dir = '${Platform.environment['HOME'] ?? '.'}/.planetdesk';
    }
    return File('$dir${Platform.pathSeparator}quality.json');
  }

  static Future<LanQuality?> load() async {
    try {
      return LanQuality.fromJson(jsonDecode(await _file.readAsString()));
    } catch (_) {
      return null;
    }
  }

  static Future<void> save(LanQuality quality) async {
    try {
      final file = _file;
      await file.parent.create(recursive: true);
      await file.writeAsString(jsonEncode(quality.toJson()), flush: true);
    } catch (_) {
      // Best effort.
    }
  }
}
