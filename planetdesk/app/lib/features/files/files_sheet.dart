import 'dart:io';

import 'package:flutter/material.dart';

import '../../core/host_files.dart';
import '../../core/native_client.dart';
import '../../core/theme.dart';

/// Which way a transfer goes. The panel offers one button per direction so a
/// transfer can never start the wrong way round.
enum FilesMode { fromPc, toPc }

/// Full-height sheet that browses the host's disks and moves files one way.
///
/// Downloads land in the app's own folder on the phone, uploads start from the
/// system document picker, and every transfer shows live progress.
class FilesSheet extends StatefulWidget {
  const FilesSheet({
    super.key,
    required this.session,
    this.mode = FilesMode.fromPc,
  });

  final NativeSession session;
  final FilesMode mode;

  @override
  State<FilesSheet> createState() => _FilesSheetState();
}

class _FilesSheetState extends State<FilesSheet> {
  late final HostFiles _files = HostFiles(widget.session);

  bool get _uploading => widget.mode == FilesMode.toPc;

  List<HostFileEntry> _entries = const [];
  String _path = '';
  bool _loading = true;
  String? _error;
  String? _status;
  double? _progress;
  bool _busy = false;

  /// Bumped on every folder change so a slow listing cannot overwrite the
  /// folder the user has already navigated to.
  int _openGeneration = 0;

  @override
  void initState() {
    super.initState();
    _open('');
  }

  Future<void> _open(String path) async {
    final generation = ++_openGeneration;
    setState(() {
      _loading = true;
      _error = null;
    });
    try {
      final entries = await _files.list(path);
      if (!mounted || generation != _openGeneration) return;
      setState(() {
        _path = path;
        _entries = entries;
        _loading = false;
      });
    } catch (e) {
      if (!mounted || generation != _openGeneration) return;
      setState(() {
        _loading = false;
        _error = e.toString();
      });
    }
  }

  /// A host or picker supplied name is not a path: separators and traversal
  /// names must never reach [File] or the upload path.
  static String _safeName(String raw) {
    final base = raw
        .replaceAll(RegExp(r'[\\/]'), '_')
        .replaceAll(RegExp(r'[\x00-\x1F]'), '')
        .trim();
    if (base.isEmpty || base == '.' || base == '..') return 'file.bin';
    return base;
  }

  String get _parent {
    if (_path.isEmpty) return '';
    final trimmed = _path.endsWith(Platform.pathSeparator)
        ? _path.substring(0, _path.length - 1)
        : _path;
    final cut = trimmed.lastIndexOf(RegExp(r'[\\/]'));
    if (cut < 0) return '';
    final head = trimmed.substring(0, cut);
    // "C:" alone means the drive list, not the drive root.
    if (head.length <= 2 && head.endsWith(':')) return '';
    return head.isEmpty ? '' : head;
  }

  /// Puts a host path on the PC clipboard as a file list.
  void _copyToPcClipboard(HostFileEntry entry) {
    widget.session.setClipboardFiles([entry.path]);
    ScaffoldMessenger.maybeOf(context)?.showSnackBar(
      SnackBar(
        content: Text('${entry.name} copied on the PC'),
        duration: const Duration(seconds: 2),
      ),
    );
  }

  Future<void> _download(HostFileEntry entry) async {
    if (_busy) return;
    setState(() {
      _busy = true;
      _progress = 0;
      _status = 'Downloading ${entry.name}';
    });
    try {
      final dir = await HostFiles.downloadDir();
      final target = File(
        '${dir.path}${Platform.pathSeparator}${_safeName(entry.name)}',
      );
      final bytes = await _files.download(
        entry.path,
        target,
        size: entry.size,
        onProgress: (done, total) {
          if (!mounted) return;
          setState(() {
            _progress = total > 0 ? done / total : null;
            _status =
                'Downloading ${entry.name}: ${_size(done)} / ${_size(total)}';
          });
        },
      );
      if (!mounted) return;
      setState(() {
        _status = 'Saved ${_size(bytes)} to ${target.path}';
      });
    } catch (e) {
      if (!mounted) return;
      setState(() => _status = 'Download failed: $e');
    } finally {
      if (mounted) {
        setState(() {
          _busy = false;
          _progress = null;
        });
      }
    }
  }

  Future<void> _upload() async {
    if (_busy) return;
    final local = await HostFiles.pickFile();
    if (local == null || !mounted) return;
    final name = _safeName(local.uri.pathSegments.last);
    final remote = _path.isEmpty
        ? name
        : '$_path${Platform.pathSeparator}$name'.replaceAll('/', r'\');
    setState(() {
      _busy = true;
      _progress = 0;
      _status = 'Sending $name';
    });
    try {
      final sent = await _files.upload(
        local,
        remote,
        onProgress: (done, total) {
          if (!mounted) return;
          setState(() {
            _progress = total > 0 ? done / total : null;
            _status = 'Sending $name: ${_size(done)} / ${_size(total)}';
          });
        },
      );
      if (!mounted) return;
      setState(() => _status = 'Sent ${_size(sent)} to $remote');
      await _open(_path);
    } catch (e) {
      if (!mounted) return;
      setState(() => _status = 'Upload failed: $e');
    } finally {
      if (mounted) {
        setState(() {
          _busy = false;
          _progress = null;
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    return Align(
      alignment: Alignment.centerRight,
      child: Container(
        width: 420,
        height: double.infinity,
        decoration: const BoxDecoration(
          color: PlanetTheme.surfaceHigh,
          borderRadius: BorderRadius.only(
            topLeft: Radius.circular(18),
            bottomLeft: Radius.circular(18),
          ),
        ),
        child: SafeArea(
          child: Column(
            children: [
              _header(context),
              if (_progress != null)
                LinearProgressIndicator(value: _progress, minHeight: 2),
              if (_status != null)
                Padding(
                  padding: const EdgeInsets.fromLTRB(14, 6, 14, 6),
                  child: Text(
                    _status!,
                    style: TextStyle(
                      fontSize: 12,
                      color: Colors.white.withValues(alpha: 0.7),
                    ),
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
              const Divider(height: 1),
              Expanded(child: _body()),
              _footer(context),
            ],
          ),
        ),
      ),
    );
  }

  Widget _header(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.fromLTRB(6, 8, 12, 8),
      child: Row(
        children: [
          IconButton(
            icon: const Icon(Icons.chevron_left),
            onPressed: () => Navigator.of(context).pop(),
          ),
          IconButton(
            icon: const Icon(Icons.arrow_upward),
            tooltip: 'Parent folder',
            onPressed: _loading
                ? null
                : () {
                    if (_path.isEmpty) return;
                    _open(_parent);
                  },
          ),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                Text(
                  _uploading ? 'Send to this folder' : 'Save from this PC',
                  style: TextStyle(
                    fontSize: 11,
                    color: Colors.white.withValues(alpha: 0.6),
                  ),
                ),
                Text(
                  _path.isEmpty ? 'This PC' : _path,
                  style: const TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w600,
                  ),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                ),
              ],
            ),
          ),
          IconButton(
            icon: const Icon(Icons.refresh),
            onPressed: _loading ? null : () => _open(_path),
          ),
        ],
      ),
    );
  }

  Widget _body() {
    if (_loading) {
      return const Center(child: CircularProgressIndicator());
    }
    if (_error != null) {
      return Padding(
        padding: const EdgeInsets.all(20),
        child: Column(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            const Icon(Icons.folder_off_outlined, size: 40),
            const SizedBox(height: 12),
            Text(_error!, textAlign: TextAlign.center),
          ],
        ),
      );
    }
    if (_entries.isEmpty) {
      return const Center(child: Text('Empty folder'));
    }
    return ListView.separated(
      itemCount: _entries.length,
      separatorBuilder: (_, _) => const Divider(height: 1),
      itemBuilder: (context, index) {
        final entry = _entries[index];
        return ListTile(
          dense: true,
          leading: Icon(
            entry.isDir ? Icons.folder : Icons.insert_drive_file_outlined,
            color: entry.isDir ? Colors.amber.shade300 : Colors.white70,
          ),
          title: Text(entry.name, maxLines: 1, overflow: TextOverflow.ellipsis),
          subtitle: entry.isDir
              ? null
              : Text(_size(entry.size), style: const TextStyle(fontSize: 11)),
          trailing: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (!_uploading)
                IconButton(
                  icon: const Icon(Icons.content_copy, size: 18),
                  tooltip: 'Copy on PC clipboard',
                  onPressed: () => _copyToPcClipboard(entry),
                ),
              if (entry.isDir)
                const Icon(Icons.chevron_right, size: 18)
              else if (!_uploading)
                IconButton(
                  icon: const Icon(Icons.download, size: 20),
                  tooltip: 'Save on this phone',
                  onPressed: _busy ? null : () => _download(entry),
                ),
            ],
          ),
          // Uploading browses for a destination folder, so a file is not a tap
          // target there; downloading treats the whole row as "save this".
          onTap: entry.isDir
              ? () => _open(entry.path)
              : (_uploading || _busy ? null : () => _download(entry)),
        );
      },
    );
  }

  Widget _footer(BuildContext context) {
    if (!_uploading) {
      return Padding(
        padding: const EdgeInsets.all(12),
        child: Text(
          'Tap a file to save it on this phone.',
          style: TextStyle(
            fontSize: 12,
            color: Colors.white.withValues(alpha: 0.6),
          ),
        ),
      );
    }
    return Padding(
      padding: const EdgeInsets.all(12),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(
            _path.isEmpty
                ? 'Open the folder that should receive the file.'
                : 'The file will be written into the folder above.',
            style: TextStyle(
              fontSize: 12,
              color: Colors.white.withValues(alpha: 0.6),
            ),
          ),
          const SizedBox(height: 10),
          FilledButton.icon(
            onPressed: (_path.isEmpty || _busy) ? null : _upload,
            icon: const Icon(Icons.upload_file, size: 18),
            label: const Text('Choose a file on this phone'),
          ),
        ],
      ),
    );
  }

  static String _size(int bytes) {
    if (bytes < 1024) return '$bytes B';
    if (bytes < 1024 * 1024) return '${(bytes / 1024).toStringAsFixed(1)} KiB';
    if (bytes < 1024 * 1024 * 1024) {
      return '${(bytes / (1024 * 1024)).toStringAsFixed(1)} MiB';
    }
    return '${(bytes / (1024 * 1024 * 1024)).toStringAsFixed(2)} GiB';
  }
}
