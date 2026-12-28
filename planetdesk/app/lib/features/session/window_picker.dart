import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';

import '../../core/strings.dart';

/// "Windows" section of the display picker: the whole screen first, then the
/// PC's windows front to back. Empty unless the host can capture windows.
class WindowPicker extends StatefulWidget {
  const WindowPicker({
    super.key,
    required this.stats,
    required this.loadWindows,
    required this.onRefresh,
    required this.onSelect,
  });

  /// Session status, see `NativeSession.stats`.
  final ValueListenable<Map<String, dynamic>> stats;

  /// Newest list received from the PC.
  final List<Map<String, dynamic>> Function() loadWindows;

  /// Asks the PC for a fresh list.
  final VoidCallback onRefresh;

  /// Window id, or 0 for the whole screen.
  final ValueChanged<int> onSelect;

  @override
  State<WindowPicker> createState() => _WindowPickerState();
}

class _WindowPickerState extends State<WindowPicker> {
  int _listCount = -1;
  List<Map<String, dynamic>> _windows = const [];

  @override
  void initState() {
    super.initState();
    if (widget.stats.value['window_supported'] == true) widget.onRefresh();
  }

  static int _int(Object? value) => (value as num?)?.toInt() ?? 0;

  @override
  Widget build(BuildContext context) {
    final s = PdStrings.of(context);
    return ValueListenableBuilder<Map<String, dynamic>>(
      valueListenable: widget.stats,
      builder: (context, stats, _) {
        if (stats['window_supported'] != true || stats['view_only'] == true) {
          return const SizedBox.shrink();
        }
        // The list is read only when a new reply arrived, not on every poll.
        final count = _int(stats['window_lists']);
        if (count != _listCount) {
          _listCount = count;
          _windows = widget.loadWindows();
        }
        final selected = _int(stats['window_selected']);
        return Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Divider(height: 8),
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 0, 8, 0),
              child: Row(
                children: [
                  Expanded(
                    child: Text(
                      s.windows,
                      style: const TextStyle(fontWeight: FontWeight.w600),
                    ),
                  ),
                  IconButton(
                    tooltip: s.refresh,
                    icon: const Icon(Icons.refresh, size: 20),
                    onPressed: widget.onRefresh,
                  ),
                ],
              ),
            ),
            _row(id: 0, selected: selected, title: s.wholeScreen),
            for (final w in _windows)
              _row(
                id: _int(w['id']),
                selected: selected,
                title: w['title'] as String? ?? '',
                subtitle: [
                  w['app'] as String? ?? '',
                  '${_int(w['width'])} × ${_int(w['height'])}',
                  if (w['minimized'] == true) s.minimized,
                ].where((part) => part.isNotEmpty).join(' · '),
              ),
          ],
        );
      },
    );
  }

  Widget _row({
    required int id,
    required int selected,
    required String title,
    String? subtitle,
  }) {
    return ListTile(
      dense: true,
      leading: Icon(
        id == selected
            ? Icons.radio_button_checked
            : Icons.radio_button_unchecked,
        size: 20,
      ),
      title: Text(title, maxLines: 1, overflow: TextOverflow.ellipsis),
      subtitle: subtitle == null ? null : Text(subtitle),
      onTap: () => widget.onSelect(id),
    );
  }
}
