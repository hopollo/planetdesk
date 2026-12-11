import 'dart:ffi';
import 'dart:io' show Platform;

import 'package:flutter/foundation.dart';

/// The Rust client library used by both the session and the relay device list.
///
/// Looked up relative to the app so a `flutter run` from `app/` finds the
/// `cargo build` output without copying files around.
DynamicLibrary openNativeLibrary() {
  if (kIsWeb) {
    throw UnsupportedError('native library is not available on the web');
  }
  // iOS: the Rust client is a static library linked into the app binary.
  if (Platform.isIOS) {
    return DynamicLibrary.process();
  }
  const candidates = [
    'planetdesk_client.dll',
    'rust/target/debug/planetdesk_client.dll',
    '../rust/target/debug/planetdesk_client.dll',
    '../../rust/target/debug/planetdesk_client.dll',
    'libplanetdesk_client.so',
    'libplanetdesk_client.dylib',
  ];
  for (final path in candidates) {
    try {
      return DynamicLibrary.open(path);
    } catch (_) {
      continue;
    }
  }
  throw StateError(
    'planetdesk_client library not found; build it with '
    '`cargo build -p planetdesk-client` first',
  );
}
