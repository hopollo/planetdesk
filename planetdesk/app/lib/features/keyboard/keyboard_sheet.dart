import 'package:flutter/material.dart';

import '../../core/scancodes.dart';
import 'keybinds.dart';

/// Remote keyboard sheet with three tabs:
///
/// * **Keyboard** - the phone's own keyboard (Gboard and friends). An invisible
///   focused field receives the IME edits and replays them as PC scancodes, so
///   typing feels native instead of using the app's old key grid.
/// * **Keys** - the keys a phone keyboard does not have: Esc, Tab, arrows,
///   Home/End/PageUp/PageDown, Insert, Delete, F1-F12, plus sticky modifiers.
/// * **Keybinds** - saved key combinations with a title (Ctrl + Shift + G...).
///   Tap to send, long-press to edit or delete, "+" to create one.
class KeyboardSheet extends StatefulWidget {
  const KeyboardSheet({
    super.key,
    required this.onKey,
    required this.onClose,
    this.onTabChanged,
  });

  /// Called for every key transition with the PC set-1 scancode.
  final void Function(int scancode, bool down) onKey;
  final VoidCallback onClose;

  /// Told which tab is shown, so the host page does not mistake the phone
  /// keyboard hiding for the Keys/Keybinds tabs as the user dismissing it.
  final ValueChanged<int>? onTabChanged;

  @override
  State<KeyboardSheet> createState() => _KeyboardSheetState();
}

class _KeyboardSheetState extends State<KeyboardSheet> {
  final _controller = TextEditingController(text: _sentinel);
  final _focus = FocusNode();
  final Set<String> _mods = <String>{};
  int _tab = 0;
  String _last = _sentinel;
  List<Keybind> _binds = const [];

  /// The field always holds this, so the phone's Delete key has something to
  /// erase. An empty field swallows backspace without any change event.
  static const _sentinel = '\u200B\u200B\u200B\u200B';

  /// Bit telling the host the "scancode" is a Unicode character (inject.rs).
  static const _unicodeFlag = 0x40000000;

  /// Symbols a phone keyboard produces that need Shift on the PC layout.
  static const _shifted = <String, String>{
    '!': '1',
    '@': '2',
    '#': '3',
    r'$': '4',
    '%': '5',
    '^': '6',
    '&': '7',
    '*': '8',
    '(': '9',
    ')': '0',
    '_': '-',
    '+': '=',
    '{': '[',
    '}': ']',
    '|': r'\',
    ':': ';',
    '"': "'",
    '~': '`',
    '<': ',',
    '>': '.',
    '?': '/',
  };

  /// Keys the mobile IME cannot send.
  static const _extraKeys = <String>[
    'Esc',
    'Tab',
    'CapsLock',
    'Home',
    'End',
    'PageUp',
    'PageDown',
    'Insert',
    'Delete',
    'Up',
    'Left',
    'Down',
    'Right',
    'Win',
    'Menu',
    'F1',
    'F2',
    'F3',
    'F4',
    'F5',
    'F6',
    'F7',
    'F8',
    'F9',
    'F10',
    'F11',
    'F12',
  ];

  @override
  void initState() {
    super.initState();
    _controller.addListener(_onChanged);
    KeybindStore.load().then((b) {
      if (mounted) setState(() => _binds = b);
    });
    WidgetsBinding.instance.addPostFrameCallback((_) => _openIme());
  }

  @override
  void dispose() {
    _controller.removeListener(_onChanged);
    _controller.dispose();
    _focus.dispose();
    super.dispose();
  }

  void _openIme() {
    if (mounted) _focus.requestFocus();
  }

  /// Replays whatever the IME inserted or removed since the last edit.
  void _onChanged() {
    final now = _controller.text;
    if (now == _last) return;
    var prefix = 0;
    while (prefix < now.length &&
        prefix < _last.length &&
        now[prefix] == _last[prefix]) {
      prefix++;
    }
    final removed = _last.length - prefix;
    final inserted = now.substring(prefix);
    for (var i = 0; i < removed; i++) {
      _tap('Backspace');
    }
    for (final rune in inserted.runes) {
      final ch = String.fromCharCode(rune);
      if (ch == '\n') {
        _tap('Enter');
      } else {
        _typeChar(ch);
      }
    }
    // Back to the sentinel so the IME never shows a growing buffer and Delete
    // always has something to remove.
    _last = _sentinel;
    if (now != _sentinel) {
      _controller.value = const TextEditingValue(
        text: _sentinel,
        selection: TextSelection.collapsed(offset: _sentinel.length),
      );
    }
  }

  void _typeChar(String ch) {
    // Shortcuts (Ctrl+C...) need real keys; plain typing goes as the exact
    // character so the host layout (AZERTY, accents, symbols) cannot mangle it.
    final shortcut = _mods.any((m) => m != 'Shift');
    if (!shortcut) {
      final cp = ch.runes.first;
      widget.onKey(_unicodeFlag | cp, true);
      widget.onKey(_unicodeFlag | cp, false);
      return;
    }
    var label = ch;
    var shift = false;
    if (_shifted.containsKey(ch)) {
      label = _shifted[ch]!;
      shift = true;
    } else if (ch.toUpperCase() != ch.toLowerCase() && ch == ch.toUpperCase()) {
      shift = true;
    }
    if (scancodeForLabel(label) == null) return;
    if (shift) widget.onKey(kScancodes['Shift']!, true);
    _tap(label);
    if (shift) widget.onKey(kScancodes['Shift']!, false);
  }

  void _tap(String label) {
    final code = scancodeForLabel(label);
    if (code == null) return;
    for (final mod in _mods) {
      final modCode = scancodeForLabel(mod);
      if (modCode != null) widget.onKey(modCode, true);
    }
    widget.onKey(code, true);
    widget.onKey(code, false);
    for (final mod in _mods) {
      final modCode = scancodeForLabel(mod);
      if (modCode != null) widget.onKey(modCode, false);
    }
    if (_mods.isNotEmpty) setState(_mods.clear);
  }

  Widget _chip(
    String label, {
    bool active = false,
    bool compact = false,
    VoidCallback? onTap,
  }) {
    return Padding(
      padding: const EdgeInsets.only(right: 6, bottom: 6),
      child: Material(
        color: active ? Colors.blueAccent : Colors.white10,
        borderRadius: BorderRadius.circular(8),
        child: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: onTap,
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
            child: Text(
              label,
              style: TextStyle(
                fontSize: 13,
                color: active ? Colors.white : Colors.white70,
              ),
            ),
          ),
        ),
      ),
    );
  }

  Widget _tabButton(int index, String label) {
    final on = _tab == index;
    return TextButton(
      onPressed: () {
        setState(() => _tab = index);
        widget.onTabChanged?.call(index);
        // The phone keyboard only shows on its own tab; the
        // other tabs take its place instead of stacking on top of it.
        if (index == 0) {
          _openIme();
        } else {
          _focus.unfocus();
        }
      },
      style: TextButton.styleFrom(
        foregroundColor: on ? Colors.white : Colors.white54,
        backgroundColor: on ? Colors.white12 : Colors.transparent,
        visualDensity: VisualDensity.compact,
      ),
      child: Text(label, style: const TextStyle(fontSize: 13)),
    );
  }

  final OverlayPortalController _barPortal = OverlayPortalController();

  /// Tabs, Ctrl/Alt and close, floating as a small pill at the top right of
  /// the screen. Nothing sits between the picture and the
  /// phone keyboard, so the line being typed stays visible.
  Widget _bar(BuildContext context) {
    final top = MediaQuery.paddingOf(context).top + 8;
    return Positioned(
      top: top,
      right: 8,
      child: Material(
        color: const Color(0xDD12161C),
        borderRadius: BorderRadius.circular(22),
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 2),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              _tabButton(0, 'Keyboard'),
              _tabButton(1, 'Keys'),
              _tabButton(2, 'Keybinds'),
              const SizedBox(width: 6),
              _mod('Ctrl', compact: true),
              _mod('Alt', compact: true),
              IconButton(
                visualDensity: VisualDensity.compact,
                onPressed: () {
                  _focus.unfocus();
                  widget.onClose();
                },
                icon: const Icon(Icons.close, size: 20),
              ),
            ],
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    if (!_barPortal.isShowing) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && !_barPortal.isShowing) _barPortal.show();
      });
    }
    return OverlayPortal(
      controller: _barPortal,
      overlayChildBuilder: _bar,
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          // One hidden field for the whole sheet: it owns the IME even while
          // another tab is showing, so switching tabs does not close it.
          SizedBox(
            height: 0,
            child: TextField(
              controller: _controller,
              focusNode: _focus,
              keyboardType: TextInputType.multiline,
              // Multi-line so Enter inserts '\n' (replayed as the Enter key)
              // instead of a single-line submit that the sheet never saw.
              maxLines: null,
              textInputAction: TextInputAction.newline,
              autocorrect: false,
              showCursor: false,
              enableInteractiveSelection: false,
              enableSuggestions: false,
              style: const TextStyle(color: Colors.transparent, fontSize: 1),
              decoration: const InputDecoration.collapsed(hintText: ''),
            ),
          ),
          if (_tab != 0)
            Container(
              width: double.infinity,
              decoration: const BoxDecoration(
                color: Color(0xEE12161C),
                border: Border(top: BorderSide(color: Colors.white12)),
              ),
              padding: const EdgeInsets.fromLTRB(8, 8, 8, 0),
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxHeight: 260),
                child: SingleChildScrollView(child: _body()),
              ),
            ),
        ],
      ),
    );
  }

  Widget _body() {
    switch (_tab) {
      case 1:
        return Wrap(
          children: [
            _mod('Shift'),
            _mod('Win'),
            for (final k in _extraKeys) _chip(k, onTap: () => _tap(k)),
          ],
        );
      case 2:
        return Wrap(
          children: [
            for (var i = 0; i < _binds.length; i++) _bindTile(i),
            Padding(
              padding: const EdgeInsets.only(right: 6, bottom: 6),
              child: ActionChip(
                avatar: const Icon(Icons.add, size: 16),
                label: const Text('New', style: TextStyle(fontSize: 13)),
                onPressed: () => _editBind(null),
              ),
            ),
          ],
        );
      default:
        return const SizedBox.shrink();
    }
  }

  /// Presses the modifiers in order, taps the key, then releases in reverse.
  void _sendBind(Keybind bind) {
    final codes = [
      for (final k in bind.keys) ?scancodeForLabel(k),
    ];
    for (final c in codes) {
      widget.onKey(c, true);
    }
    for (final c in codes.reversed) {
      widget.onKey(c, false);
    }
  }

  Widget _bindTile(int i) {
    final bind = _binds[i];
    return Padding(
      padding: const EdgeInsets.only(right: 6, bottom: 6),
      child: Material(
        color: Colors.white10,
        borderRadius: BorderRadius.circular(8),
        child: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: () => _sendBind(bind),
          onLongPress: () => _bindMenu(i),
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                Text(bind.title, style: const TextStyle(fontSize: 13)),
                Text(
                  bind.combo,
                  style: const TextStyle(fontSize: 11, color: Colors.white54),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }

  Future<void> _bindMenu(int i) async {
    final action = await showModalBottomSheet<String>(
      context: context,
      builder: (ctx) => SafeArea(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            ListTile(
              leading: const Icon(Icons.edit),
              title: const Text('Edit'),
              onTap: () => Navigator.pop(ctx, 'edit'),
            ),
            ListTile(
              leading: const Icon(Icons.delete_outline),
              title: const Text('Delete'),
              onTap: () => Navigator.pop(ctx, 'delete'),
            ),
          ],
        ),
      ),
    );
    if (!mounted || action == null) return;
    if (action == 'edit') {
      await _editBind(i);
    } else {
      setState(() => _binds = [..._binds]..removeAt(i));
      KeybindStore.save(_binds);
    }
  }

  Future<void> _editBind(int? index) async {
    final result = await showKeybindEditor(
      context,
      initial: index == null ? null : _binds[index],
    );
    if (result == null || !mounted) return;
    setState(() {
      final next = [..._binds];
      if (index == null) {
        next.add(result);
      } else {
        next[index] = result;
      }
      _binds = next;
    });
    KeybindStore.save(_binds);
  }

  Widget _mod(String label, {bool compact = false}) {
    final on = _mods.contains(label);
    return _chip(
      label,
      compact: compact,
      active: on,
      onTap: () => setState(() {
        if (!_mods.remove(label)) _mods.add(label);
      }),
    );
  }
}
