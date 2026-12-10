import 'dart:async';
import 'dart:typed_data';

import 'package:flutter/material.dart';

import '../../core/native_client.dart';

/// Remote shell.
///
/// Each tab is a ConPTY on the host. Output is polled from the session buffer
/// and rendered as plain monospace text: escape sequences are stripped, so a
/// full terminal emulator is not needed for everyday commands.
class TerminalPage extends StatefulWidget {
  const TerminalPage({super.key, required this.session});

  final NativeSession session;

  @override
  State<TerminalPage> createState() => _TerminalPageState();
}

const int _maxTabs = 5;
const int _maxBuffer = 240000;

class _Tab {
  _Tab(this.id, this.title, this.shell);

  final int id;
  final String title;
  final String shell;
  final StringBuffer raw = StringBuffer();
  final ScrollController scroll = ScrollController();
  final TextEditingController input = TextEditingController();
  final FocusNode focus = FocusNode();

  bool closed = false;
  int exitCode = 0;
  String error = '';
  int cols = 100;
  int rows = 30;
}

class _TerminalPageState extends State<TerminalPage> {
  final List<_Tab> _tabs = [];
  int _active = 0;
  int _nextId = 1;
  Timer? _ticker;
  bool _polling = false;
  bool _dirty = false;
  int _lastCols = 0;
  int _lastRows = 0;

  @override
  void initState() {
    super.initState();
    _tabs.add(_newTab('cmd'));
    _open(_tabs.first);
    _ticker = Timer.periodic(const Duration(milliseconds: 80), (_) => _pump());
  }

  @override
  void dispose() {
    _ticker?.cancel();
    for (final tab in _tabs) {
      widget.session.terminalClose(tab.id);
      tab.scroll.dispose();
      tab.input.dispose();
      tab.focus.dispose();
    }
    super.dispose();
  }

  _Tab _newTab(String shell) {
    final id = _nextId++;
    final tab = _Tab(id, 'shell $id', shell);
    _tabs.add(tab);
    return tab;
  }

  void _open(_Tab tab) {
    widget.session.terminalOpen(
      tab.id,
      cols: tab.cols,
      rows: tab.rows,
      shell: tab.shell,
    );
  }

  void _pump() {
    if (_polling || !mounted) return;
    _polling = true;
    try {
      final chunk = Uint8List(16384);
      for (final tab in _tabs) {
        var got = 0;
        while (true) {
          final n = widget.session.terminalPoll(tab.id, chunk);
          if (n <= 0) break;
          got += n;
          tab.raw.write(_decode(chunk, n));
          if (tab.raw.length > _maxBuffer) {
            final text = tab.raw.toString();
            tab.raw
              ..clear()
              ..write(text.substring(text.length - _maxBuffer));
          }
        }
        if (got > 0) {
          _dirty = true;
          _scrollToEnd(tab);
        }
      }
      final status = widget.session.terminalStatus();
      if (status != null) {
        for (final entry in (status['terminals'] as List<dynamic>? ?? [])) {
          final map = entry as Map<String, dynamic>;
          final id = (map['id'] as num?)?.toInt();
          _Tab? tab;
          for (final t in _tabs) {
            if (t.id == id) {
              tab = t;
              break;
            }
          }
          if (tab == null) continue;
          final closed = map['closed'] == true;
          final exit = (map['exit_code'] as num?)?.toInt() ?? 0;
          final error = map['error'] as String? ?? '';
          if (tab.closed != closed ||
              tab.exitCode != exit ||
              tab.error != error) {
            tab.closed = closed;
            tab.exitCode = exit;
            tab.error = error;
            _dirty = true;
          }
        }
      }
      if (_dirty && mounted) {
        _dirty = false;
        setState(() {});
      }
    } finally {
      _polling = false;
    }
  }

  String _decode(Uint8List bytes, int n) =>
      String.fromCharCodes(bytes.sublist(0, n));

  void _scrollToEnd(_Tab tab) {
    if (!tab.scroll.hasClients) return;
    final pos = tab.scroll.position;
    if (pos.maxScrollExtent - pos.pixels > 120) return;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!tab.scroll.hasClients) return;
      tab.scroll.jumpTo(tab.scroll.position.maxScrollExtent);
    });
  }

  void _send(_Tab tab, List<int> bytes) {
    if (tab.closed) return;
    widget.session.terminalInput(tab.id, bytes);
  }

  void _submit(_Tab tab) {
    final text = tab.input.text;
    if (text.isEmpty) return;
    _send(tab, [..._encodeText(text), 13]);
    tab.input.clear();
  }

  List<int> _encodeText(String text) => text.codeUnits;

  void _addTab(String shell) {
    if (_tabs.length >= _maxTabs) return;
    final tab = _newTab(shell);
    _open(tab);
    setState(() => _active = _tabs.indexOf(tab));
  }

  void _closeTab(int index) {
    final tab = _tabs[index];
    widget.session.terminalClose(tab.id);
    setState(() {
      _tabs.removeAt(index);
      if (_active >= _tabs.length) _active = _tabs.length - 1;
    });
    tab.scroll.dispose();
    tab.input.dispose();
    tab.focus.dispose();
  }

  void _resizeIfNeeded(BoxConstraints c) {
    final cols = (c.maxWidth / 8.2).floor().clamp(20, 400);
    final rows = ((c.maxHeight - 8) / 17).floor().clamp(5, 200);
    if (cols == _lastCols && rows == _lastRows) return;
    _lastCols = cols;
    _lastRows = rows;
    for (final tab in _tabs) {
      if (tab.closed) continue;
      tab.cols = cols;
      tab.rows = rows;
      widget.session.terminalResize(tab.id, cols, rows);
    }
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final tab = _tabs.isEmpty
        ? null
        : _tabs[_active.clamp(0, _tabs.length - 1)];
    return Scaffold(
      backgroundColor: const Color(0xFF101317),
      appBar: AppBar(
        title: const Text('Terminal'),
        backgroundColor: const Color(0xFF171C22),
        actions: [
          PopupMenuButton<String>(
            tooltip: 'New shell',
            enabled: _tabs.length < _maxTabs,
            icon: const Icon(Icons.add),
            onSelected: _addTab,
            itemBuilder: (_) => const [
              PopupMenuItem(value: 'cmd', child: Text('Command Prompt')),
              PopupMenuItem(value: 'powershell', child: Text('PowerShell')),
            ],
          ),
        ],
      ),
      body: Column(
        children: [
          SizedBox(
            height: 42,
            child: ListView.separated(
              scrollDirection: Axis.horizontal,
              padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
              itemCount: _tabs.length,
              separatorBuilder: (_, _) => const SizedBox(width: 6),
              itemBuilder: (_, i) {
                final t = _tabs[i];
                final selected = i == _active;
                return Material(
                  color: selected
                      ? theme.colorScheme.primary.withValues(alpha: 0.22)
                      : const Color(0xFF1B2129),
                  borderRadius: BorderRadius.circular(8),
                  child: InkWell(
                    borderRadius: BorderRadius.circular(8),
                    onTap: () {
                      setState(() => _active = i);
                      t.focus.requestFocus();
                    },
                    child: Padding(
                      padding: const EdgeInsets.only(left: 12, right: 4),
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          Icon(
                            t.closed ? Icons.terminal : Icons.chevron_right,
                            size: 15,
                            color: t.closed
                                ? Colors.white38
                                : theme.colorScheme.primary,
                          ),
                          const SizedBox(width: 6),
                          Text(
                            t.title,
                            style: TextStyle(
                              fontSize: 12,
                              color: selected ? Colors.white : Colors.white70,
                            ),
                          ),
                          const SizedBox(width: 4),
                          IconButton(
                            visualDensity: VisualDensity.compact,
                            iconSize: 14,
                            icon: const Icon(Icons.close),
                            tooltip: 'Close shell',
                            onPressed: () => _closeTab(i),
                          ),
                        ],
                      ),
                    ),
                  ),
                );
              },
            ),
          ),
          Expanded(
            child: tab == null
                ? const Center(child: Text('No shells'))
                : LayoutBuilder(
                    builder: (context, constraints) {
                      _resizeIfNeeded(constraints);
                      return _TerminalView(
                        tab: tab,
                        text: renderTerminalText(tab.raw.toString()),
                      );
                    },
                  ),
          ),
          if (tab != null) _inputBar(tab),
        ],
      ),
    );
  }

  Widget _inputBar(_Tab tab) {
    final statusColor = tab.closed ? Colors.white38 : Colors.white;
    return Container(
      color: const Color(0xFF171C22),
      padding: const EdgeInsets.fromLTRB(8, 6, 8, 10),
      child: Column(
        children: [
          if (tab.closed)
            Padding(
              padding: const EdgeInsets.only(bottom: 4),
              child: Text(
                tab.error.isEmpty
                    ? 'shell exited (${tab.exitCode})'
                    : 'shell exited (${tab.exitCode}): ${tab.error}',
                style: const TextStyle(
                  color: Colors.orangeAccent,
                  fontSize: 11,
                ),
              ),
            ),
          Row(
            children: [
              _keyButton('Ctrl+C', () => _send(tab, [3])),
              _keyButton('Ctrl+D', () => _send(tab, [4])),
              _keyButton('Tab', () => _send(tab, [9])),
              _keyButton('↑', () => _send(tab, [27, 91, 65])),
              _keyButton('↓', () => _send(tab, [27, 91, 66])),
              const SizedBox(width: 6),
              Expanded(
                child: TextField(
                  controller: tab.input,
                  focusNode: tab.focus,
                  enabled: !tab.closed,
                  autocorrect: false,
                  enableSuggestions: false,
                  style: TextStyle(
                    fontFamily: 'monospace',
                    fontSize: 13,
                    color: statusColor,
                  ),
                  decoration: const InputDecoration(
                    isDense: true,
                    hintText: 'type a command, Enter to run',
                    border: OutlineInputBorder(),
                  ),
                  onSubmitted: (_) => _submit(tab),
                ),
              ),
              const SizedBox(width: 6),
              IconButton.filledTonal(
                tooltip: 'Run',
                onPressed: tab.closed ? null : () => _submit(tab),
                icon: const Icon(Icons.keyboard_return, size: 18),
              ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _keyButton(String label, VoidCallback onTap) => Padding(
    padding: const EdgeInsets.only(right: 4),
    child: TextButton(
      style: TextButton.styleFrom(
        minimumSize: const Size(0, 30),
        padding: const EdgeInsets.symmetric(horizontal: 8),
        visualDensity: VisualDensity.compact,
      ),
      onPressed: onTap,
      child: Text(label, style: const TextStyle(fontSize: 11)),
    ),
  );
}

class _TerminalView extends StatelessWidget {
  const _TerminalView({required this.tab, required this.text});

  final _Tab tab;
  final String text;

  @override
  Widget build(BuildContext context) {
    return Container(
      color: const Color(0xFF0C0F13),
      padding: const EdgeInsets.fromLTRB(10, 6, 10, 6),
      child: SingleChildScrollView(
        controller: tab.scroll,
        child: SizedBox(
          width: double.infinity,
          child: SelectableText(
            text.isEmpty ? ' ' : text,
            style: const TextStyle(
              fontFamily: 'monospace',
              fontSize: 12.5,
              height: 1.35,
              color: Color(0xFFD6E2EA),
            ),
          ),
        ),
      ),
    );
  }
}

/// Turns raw ConPTY output into readable text.
///
/// ConPTY emits VT sequences even for cmd.exe. Colors and cursor moves are not
/// reproduced, but line breaks, tabs and progress-line `\r` overwrites are.
String renderTerminalText(String raw) {
  var s = raw;
  // OSC (window title, hyperlinks) terminated by BEL or ST.
  s = s.replaceAll(RegExp(r'\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)'), '');
  // CSI: colors, cursor moves, erase, mode sets.
  s = s.replaceAll(RegExp(r'\x1b\[[0-9;?<>=]*[ -/]*[@-~]'), '');
  // Charset selection and single-character escapes.
  s = s.replaceAll(RegExp(r'\x1b[()][0-9A-Za-z]'), '');
  s = s.replaceAll(RegExp(r'\x1b[@-_]'), '');
  // Remaining control characters except tab and newline.
  s = s.replaceAll(RegExp(r'[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]'), '');

  // A bare \r returns to column 0, so later text on the same line wins.
  final lines = s.split('\n');
  for (var i = 0; i < lines.length; i++) {
    final line = lines[i];
    final cr = line.lastIndexOf('\r');
    if (cr >= 0) {
      // `\r` just before the line end came from `\r\n`: keep the text.
      lines[i] = cr == line.length - 1
          ? line.substring(0, cr)
          : line.substring(cr + 1);
    }
  }
  return lines.join('\n');
}
