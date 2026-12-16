import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';

import 'native_client.dart';

/// One entry of a host directory.
class HostFileEntry {
  const HostFileEntry({
    required this.name,
    required this.path,
    required this.isDir,
    required this.size,
    required this.mtime,
  });

  final String name;
  final String path;
  final bool isDir;
  final int size;
  final int mtime;

  static HostFileEntry? fromJson(Object? raw) {
    if (raw is! Map) return null;
    return HostFileEntry(
      name: raw['name'] as String? ?? '',
      path: raw['path'] as String? ?? '',
      isDir: raw['dir'] as bool? ?? false,
      size: (raw['size'] as num?)?.toInt() ?? 0,
      mtime: (raw['mtime'] as num?)?.toInt() ?? 0,
    );
  }
}

/// Progress callback: bytes transferred and the expected total.
typedef TransferProgress = void Function(int done, int total);

/// Moves files between the controller and the host.
///
/// The controller walks each file one chunk per round trip, which keeps the
/// protocol trivial and lets the UI report progress after every slice.
class HostFiles {
  HostFiles(this._session);

  final NativeSession _session;
  static const int chunkSize = 128 * 1024;

  static const MethodChannel _channel = MethodChannel('planetdesk/files');

  /// Base name of a local path, used when dropping files onto a session.
  static String localName(String path) {
    final parts = path.split(RegExp(r'[\\/]')).where((part) => part.isNotEmpty);
    return parts.isEmpty ? 'file' : parts.last;
  }

  /// Where downloads land on the phone (`Android/data/.../files/PlanetDesk`).
  static Future<Directory> downloadDir() async {
    try {
      final path = await _channel.invokeMethod<String>('downloadDir');
      if (path != null && path.isNotEmpty) {
        final dir = Directory(path);
        if (!dir.existsSync()) dir.createSync(recursive: true);
        return dir;
      }
    } on MissingPluginException {
      // Desktop/tests: fall back to the temp folder.
    }
    final fallback = Directory(
      '${Directory.systemTemp.path}${Platform.pathSeparator}planetdesk',
    );
    if (!fallback.existsSync()) fallback.createSync(recursive: true);
    return fallback;
  }

  /// Opens the system document picker and copies the choice into the cache.
  static Future<File?> pickFile() async {
    try {
      final picked = await _channel.invokeMapMethod<String, Object?>('pickFile');
      final path = picked?['path'] as String?;
      if (path == null) return null;
      return File(path);
    } on MissingPluginException {
      return null;
    }
  }

  /// Lists a host directory. An empty path lists the drives.
  Future<List<HostFileEntry>> list(String path) async {
    final before = _listRevision();
    _session.fileList(path);
    final listing = await _await(
      () => _listRevision() > before ? _listing() : null,
      timeout: const Duration(seconds: 8),
      tag: 'list $path',
    );
    final error = listing['error'] as String? ?? '';
    if (error.isNotEmpty) throw FileTransferException(error);
    final entries = (listing['entries'] as List? ?? const [])
        .map(HostFileEntry.fromJson)
        .whereType<HostFileEntry>()
        .toList();
    entries.sort((a, b) {
      if (a.isDir != b.isDir) return a.isDir ? -1 : 1;
      return a.name.toLowerCase().compareTo(b.name.toLowerCase());
    });
    return entries;
  }

  /// Downloads [remotePath] into [target] and returns the bytes written.
  Future<int> download(
    String remotePath,
    File target, {
    int size = 0,
    TransferProgress? onProgress,
  }) async {
    final sink = target.openWrite();
    var offset = 0;
    var total = size;
    try {
      while (true) {
        final before = _chunkRevision();
        _session.fileRead(remotePath, offset, chunkSize);
        final meta = await _await(
          () => _chunkRevision() > before ? _chunkMeta() : null,
          timeout: const Duration(seconds: 20),
          tag: 'read $remotePath@$offset',
        );
        final error = meta['error'] as String? ?? '';
        if (error.isNotEmpty) throw FileTransferException(error);
        total = (meta['total'] as num?)?.toInt() ?? total;
        final length = (meta['len'] as num?)?.toInt() ?? 0;
        if (length <= 0) break;
        final buffer = Uint8List(length);
        final copied = _session.fileTake(buffer);
        if (copied <= 0) throw FileTransferException('chunk payload missing');
        sink.add(buffer.sublist(0, copied));
        offset += copied;
        onProgress?.call(offset, total);
        if (meta['eof'] as bool? ?? false) break;
      }
    } finally {
      await sink.flush();
      await sink.close();
    }
    return offset;
  }

  /// Uploads [local] to the host as [remotePath].
  Future<int> upload(
    File local,
    String remotePath, {
    TransferProgress? onProgress,
  }) async {
    final result = await _upload(local, remotePath, onProgress: onProgress);
    return result.bytes;
  }

  /// Uploads [local] into the host's received-files folder (configured folder
  /// or the signed-in user's Downloads). Returns the path the host wrote.
  Future<String> dropFile(
    File local, {
    TransferProgress? onProgress,
  }) async {
    final name = localName(local.path);
    final result = await _upload(
      local,
      '@drop/$name',
      onProgress: onProgress,
    );
    return result.path;
  }

  Future<({int bytes, String path})> _upload(
    File local,
    String remotePath, {
    TransferProgress? onProgress,
  }) async {
    final total = local.lengthSync();
    if (total == 0) {
      final before = _writeRevision();
      _session.fileWrite(remotePath, 0, Uint8List(0), truncate: true);
      final ack = await _await(
        () => _writeRevision() > before ? _writtenMeta() : null,
        timeout: const Duration(seconds: 20),
        tag: 'write $remotePath@0',
      );
      final error = ack['error'] as String? ?? '';
      if (error.isNotEmpty) throw FileTransferException(error);
      final path = ack['path'] as String? ?? remotePath;
      return (bytes: 0, path: path);
    }
    var offset = 0;
    var target = remotePath;
    while (true) {
      final slice = await _readSlice(local, offset);
      if (slice.isEmpty) break;
      final before = _writeRevision();
      _session.fileWrite(
        remotePath,
        offset,
        slice,
        truncate: offset == 0,
      );
      final ack = await _await(
        () => _writeRevision() > before ? _writtenMeta() : null,
        timeout: const Duration(seconds: 20),
        tag: 'write $remotePath@$offset',
      );
      final error = ack['error'] as String? ?? '';
      if (error.isNotEmpty) throw FileTransferException(error);
      final written = (ack['written'] as num?)?.toInt() ?? 0;
      if (written <= 0) throw FileTransferException('host wrote nothing');
      final path = ack['path'] as String? ?? '';
      if (path.isNotEmpty) target = path;
      offset += written;
      onProgress?.call(offset, total);
      if (offset >= total) break;
    }
    return (bytes: offset, path: target);
  }

  Future<Uint8List> _readSlice(File file, int offset) async {
    final handle = await file.open();
    try {
      await handle.setPosition(offset);
      return await handle.read(chunkSize);
    } finally {
      await handle.close();
    }
  }

  Map<String, Object?>? _listing() {
    final raw = _session.listingJson();
    if (raw.isEmpty) return null;
    final decoded = jsonDecode(raw);
    return decoded is Map ? decoded.cast<String, Object?>() : null;
  }

  Map<String, Object?> _chunkMeta() {
    final stats = _session.stats.value;
    final raw = stats['file_chunk'];
    return raw is Map ? raw.cast<String, Object?>() : const {};
  }

  Map<String, Object?> _writtenMeta() {
    final stats = _session.stats.value;
    final raw = stats['file_written'];
    return raw is Map ? raw.cast<String, Object?>() : const {};
  }

  int _listRevision() =>
      (_session.stats.value['file_lists'] as num?)?.toInt() ?? 0;
  int _chunkRevision() =>
      (_session.stats.value['file_chunks'] as num?)?.toInt() ?? 0;
  int _writeRevision() =>
      (_session.stats.value['file_writes'] as num?)?.toInt() ?? 0;

  /// Polls [probe] until it yields a value or the timeout expires.
  Future<Map<String, Object?>> _await(
    Map<String, Object?>? Function() probe, {
    required Duration timeout,
    required String tag,
  }) async {
    final deadline = DateTime.now().add(timeout);
    while (DateTime.now().isBefore(deadline)) {
      final value = probe();
      if (value != null) return value;
      await Future<void>.delayed(const Duration(milliseconds: 10));
    }
    throw FileTransferException('$tag timed out');
  }
}

/// A file operation the host refused or that timed out.
class FileTransferException implements Exception {
  FileTransferException(this.message);

  final String message;

  @override
  String toString() => message;
}
