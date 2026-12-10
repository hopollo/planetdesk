import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';

import '../../core/scancodes.dart';

/// A saved key combination, like "Screenshot" = Win + Shift + S.
class Keybind {
  Keybind({required this.title, required this.keys});

  final String title;

  /// Modifiers first, then the main key, e.g. ['Ctrl', 'Shift', 'G'].
  final List<String> keys;

  String get combo => keys.join(' + ');

  Map<String, dynamic> toJson() => {'title': title, 'keys': keys};

  static Keybind? fromJson(Object? json) {
    if (json is! Map) return null;
    final keys = (json['keys'] as List?)?.whereType<String>().toList();
    if (keys == null || keys.isEmpty) return null;
    return Keybind(
      title: json['title'] as String? ?? keys.join(' + '),
      keys: keys,
    );
  }
}

const kKeybindModifiers = ['Ctrl', 'Shift', 'Alt', 'Win'];

/// Keys offered as the main key of a combination.
final kKeybindKeys = [
  'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', //
  'N', 'O', 'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', //
  '1', '2', '3', '4', '5', '6', '7', '8', '9', '0', //
  'F1', 'F2', 'F3', 'F4', 'F5', 'F6', 'F7', 'F8', 'F9', 'F10', 'F11', //
  'F12', 'Esc', 'Tab', 'Enter', 'Space', 'Backspace', 'Delete', //
  'Insert', 'Home', 'End', 'PageUp', 'PageDown', 'Up', 'Down', 'Left', //
  'Right', 'PrintScreen', //
].where((k) => scancodeForLabel(k) != null).toList();

List<Keybind> defaultKeybinds() => [
  Keybind(title: 'Copy', keys: ['Ctrl', 'C']),
  Keybind(title: 'Paste', keys: ['Ctrl', 'V']),
  Keybind(title: 'Undo', keys: ['Ctrl', 'Z']),
  Keybind(title: 'Switch window', keys: ['Alt', 'Tab']),
  Keybind(title: 'Task Manager', keys: ['Ctrl', 'Shift', 'Esc']),
  Keybind(title: 'Screenshot', keys: ['Win', 'Shift', 'S']),
];

/// Saved on the device in a small JSON file (plugin-free like the layouts).
class KeybindStore {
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
    return File('$dir${Platform.pathSeparator}keybinds.json');
  }

  static Future<List<Keybind>> load() async {
    try {
      final file = _file;
      if (!await file.exists()) return defaultKeybinds();
      final json = jsonDecode(await file.readAsString());
      if (json is! List) return defaultKeybinds();
      return json.map(Keybind.fromJson).whereType<Keybind>().toList();
    } catch (_) {
      return defaultKeybinds();
    }
  }

  static Future<void> save(List<Keybind> binds) async {
    try {
      final file = _file;
      await file.parent.create(recursive: true);
      await file.writeAsString(
        jsonEncode(binds.map((b) => b.toJson()).toList()),
        flush: true,
      );
    } catch (_) {
      // Best effort.
    }
  }
}

/// Dialog to create or edit a combination: a title, modifier toggles and one
/// main key. Returns null when cancelled.
Future<Keybind?> showKeybindEditor(BuildContext context, {Keybind? initial}) {
  return showDialog<Keybind>(
    context: context,
    builder: (_) => _KeybindEditor(initial: initial),
  );
}

class _KeybindEditor extends StatefulWidget {
  const _KeybindEditor({this.initial});
  final Keybind? initial;

  @override
  State<_KeybindEditor> createState() => _KeybindEditorState();
}

class _KeybindEditorState extends State<_KeybindEditor> {
  late final TextEditingController _title;
  final Set<String> _mods = {};
  String? _key;

  @override
  void initState() {
    super.initState();
    final init = widget.initial;
    _title = TextEditingController(text: init?.title ?? '');
    if (init != null) {
      for (final k in init.keys) {
        if (kKeybindModifiers.contains(k)) {
          _mods.add(k);
        } else {
          _key = k;
        }
      }
    }
  }

  @override
  void dispose() {
    _title.dispose();
    super.dispose();
  }

  List<String> get _keys => [
    for (final m in kKeybindModifiers)
      if (_mods.contains(m)) m,
    ?_key,
  ];

  Widget _chip(String label, bool on, VoidCallback onTap) => Padding(
    padding: const EdgeInsets.only(right: 6, bottom: 6),
    child: ChoiceChip(
      label: Text(label, style: const TextStyle(fontSize: 12)),
      selected: on,
      visualDensity: VisualDensity.compact,
      onSelected: (_) => setState(onTap),
    ),
  );

  @override
  Widget build(BuildContext context) {
    final keys = _keys;
    final valid = _key != null;
    return AlertDialog(
      title: Text(widget.initial == null ? 'New keybind' : 'Edit keybind'),
      content: SizedBox(
        width: 420,
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              TextField(
                controller: _title,
                decoration: const InputDecoration(
                  labelText: 'Title',
                  hintText: 'e.g. Screenshot',
                ),
              ),
              const SizedBox(height: 12),
              Text(
                keys.isEmpty ? 'Pick the keys' : keys.join(' + '),
                style: const TextStyle(
                  fontSize: 16,
                  fontWeight: FontWeight.w600,
                ),
              ),
              const SizedBox(height: 8),
              const Text('Modifiers', style: TextStyle(fontSize: 12)),
              Wrap(
                children: [
                  for (final m in kKeybindModifiers)
                    _chip(m, _mods.contains(m), () {
                      if (!_mods.remove(m)) _mods.add(m);
                    }),
                ],
              ),
              const SizedBox(height: 6),
              const Text('Key', style: TextStyle(fontSize: 12)),
              Wrap(
                children: [
                  for (final k in kKeybindKeys)
                    _chip(k, _key == k, () => _key = _key == k ? null : k),
                ],
              ),
            ],
          ),
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('Cancel'),
        ),
        FilledButton(
          onPressed: valid
              ? () {
                  final title = _title.text.trim();
                  Navigator.of(context).pop(
                    Keybind(
                      title: title.isEmpty ? keys.join(' + ') : title,
                      keys: keys,
                    ),
                  );
                }
              : null,
          child: const Text('Save'),
        ),
      ],
    );
  }
}
